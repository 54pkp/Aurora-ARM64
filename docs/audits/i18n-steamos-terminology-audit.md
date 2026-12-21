# SteamOS 风格界面：本地化与掌机窄窗审计

基线 `2b4ea523` · Side-04 / slot-08 · 审计范围为 `apps/desktop/src/bigpicture/**` 的 Rust 源码（含嵌套 Steam UI、设置、Odin 和 Decky 实现）及 `crates/i18n/locales/{zh-CN,es,fr,ru}.toml`。这是静态审计，不是切换实际设备语言后的验收；**没有运行 Cargo、渲染或设备测试，也没有修改语言包或业务代码**。

**先修什么：** 先补源码显式查表但四个包都没有的键，再修运行时只会二选一的界面文案。只补词表不能修复后者。三份西文词表有连续的大段英语原文，哪怕键集合完全相同也一样会看到英文。最后按控件类型缩短中文；避免为省字删掉安全限制、只读状态或原样保留的技术标识。

## 1. 目录一致性和语义覆盖是两个问题

平铺 TOML 由解析器读取（不是按等号计数）。四种语言各 **4,884** 键；并集/交集均 **4,884**。相对于彼此缺项 **0**。逐值提取未转义的简单占位符 `{name}` / `{}`，比较英文键与译文的占位符多重集：四种语言均 **0** 个不一致。只比较占位符，不代表译文正确。原值与英文键逐字符相同：中 27、西 188、法 233、俄 151；含 CPU、Steam Deck、格式模板、单位、同形词，不能把这些数字相加当成漏翻数。下文分别列出实际英语句子和应保留项。

对范围内所有 Rust 文件作词法扫描，按括号嵌套提取直接作为 `t!`、`tr`、`translate`、`n!` 第一个参数的源字符串；测试文件和显式测试体不计入界面清单。检查了 **4,318 处、2,316 个不同字面键**，下表两键均能定位实际 Decky 设置界面且四包全缺。这不是动态键的母集。代码行均以基线 1 起算；下表和后续源码表的相对路径均相对 `apps/desktop/src/bigpicture/`，语言包行相对 `crates/i18n/locales/`。

| 源码位置 | 英文 key | zh-CN | es | fr | ru |
|---|---|---|---|---|---|
| quick_access/decky.rs:1502 | Updates Aurora local shelves only (never modifies Steam VDF). | 只更新 Aurora 本地书架，不修改 Steam VDF。 | Solo se actualizan las colecciones locales de Aurora; no se modifica el VDF de Steam. | Seuls les rayons locaux d’Aurora sont mis à jour. Le fichier VDF de Steam n’est pas modifié. | Обновляются только локальные полки Aurora. Файл VDF Steam не меняется. |
| quick_access/decky.rs:1540 | Saves strictly to Aurora local custom artwork (never modifies Steam VDF or Steam grid). | 仅保存到 Aurora 的本地自定义图片；不修改 Steam VDF 或网格封面。 | Solo se guardan ilustraciones personalizadas locales de Aurora. No se modifican el VDF ni las imágenes de la cuadrícula de Steam. | L’enregistrement concerne uniquement les illustrations personnalisées locales d’Aurora, sans modifier le VDF ni les images de grille de Steam. | Изображения сохраняются только локально в Aurora. Файл VDF и обложки сетки Steam не меняются. |

## 2. 中文术语裁决：Valve 公开译法 vs 本项目口径

| 对象 | 基线实例 | 本审计的处理 |
|---|---|---|
| Account | Account → 账号；登录列表混用“账户”。 | 项目登录身份统一“账号”。Valve 的[家庭监护支持页](https://help.steampowered.com/zh-cn/faqs/view/6B1A-66BE-E911-3D98)也使用“帐户”，所以“不用帐户”是项目规范，不能作为 Valve 官方规则。资金账户、账单不得机械替换。 |
| Sleep / standby / suspend | Sleep → 睡眠；Standby → 待机 | 用户电源菜单用“睡眠”；内核挂起、NPU 深度休眠、设备待机分别描述不同状态。只改明确指掌机睡眠的文本。 |
| Controller / Gamepad | Controller → 控制器；Gamepad → 手柄 | [Valve 的 Steam 输入指南](https://partner.steamgames.com/doc/features/steam_controller/getting_started_for_players?l=schinese)支持“控制器”。通用设备选择、校准及设置页用“控制器”；模拟 XInput 手柄、区别于键鼠的输入类可用“手柄”。 |
| FPS limit / Scaling mode / Shader pre-caching | 帧率上限／画面缩放模式／着色器预缓存 | 控件用“帧率限制／缩放模式／着色器预缓存”；解释上限的句子不必替换。“显示缩放”若区别于游戏画面缩放，保留限定词。 |
| Quick Access / Properties / Compatibility | 快捷菜单／属性／兼容性 | 采用项目短标签“快速访问”。“属性”亦见[Valve 叠加界面说明](https://help.steampowered.com/zh-cn/faqs/view/3978-072C-18DF-FBF9)；兼容性保持。 |
| Soundtracks / Non-Steam game | 原声音轨（与“原声带”并存）／非 Steam 游戏 | [Steamworks 中文文档](https://partner.steamgames.com/doc/store/application/soundtrackapp?l=schinese)采用“原声音轨”。商店类别、资源类型保留“原声音轨”；若产品决定全文用“原声带”，不能标成 Valve 官方原文。非 Steam 游戏不改。 |
| Family View | Family View PIN → 家庭监护 PIN 码 | 官方历史功能名称是[家庭监护](https://help.steampowered.com/zh-cn/faqs/view/6B1A-66BE-E911-3D98)，不同于现行[Steam 家庭](https://help.steampowered.com/zh-cn/faqs/view/054C-3167-DD7F-49D4)。不为对齐英文词形而批量替换成“家庭视图”，也不要把 Aurora 本地 PIN 写成 Steam 账号权限。 |
| Performance overlay | 性能叠加层／性能浮层级别 | 项目控件采用“性能叠层／性能叠层级别”。[Valve 性能监视器](https://help.steampowered.com/zh-cn/faqs/view/3462-cd4c-36bd-5767)和“Steam 叠加界面”是不同语境，不作为特定 Deck 页面逐字译名的证据。未核对任何特定 SteamOS 镜像或设备菜单。 |

**译者边界：** 保留技术协议、环境变量、按键名、型号、真实音频端点名、用户/插件提供的内容。不翻译持久化 ID；内部枚举 `none/auto/default` 必须在表现层映射到已有键 None/Auto/Default（基线中文“无／自动／默认”），不能翻译后再用作内部键。下方“Action Set Default”是一个可见的混排例子；设备名或用户自己命名的动作集则保持。

## 3. zh-CN 的逐键修订清单（37 键）

按项目显示口径，逐键替换以下行；“术语冲突”计数即本表的不同键数，包含统一编辑口径的项目，不是 37 处 Valve 译名错误。若决定采用产品专名“原声带”或“家庭视图”，应另行决策，不要与下表的官方优先口径混跑。

| 位置 | 英文 key | 当前值 | 推荐新值 | 原因 |
| --- | --- | --- | --- | --- |
| zh-CN.toml:504 | The in-game controller menu is unavailable. Check InputPlumber and its active profile. | 游戏内手柄菜单不可用，请检查 InputPlumber 及其当前配置。 | 游戏内控制器菜单不可用。请检查 InputPlumber 及其当前配置。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:782 | My account | 我的账户 | 我的账号 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:783 | Account details, Steam Guard, stolen accounts | 账户明细、Steam 令牌、账户被盗 | 账号详情、Steam 令牌、账号被盗 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:825 | Couldn't read your listings. Is the market available on your account? | 无法读取你的挂单。你的账户可以使用社区市场吗？ | 无法读取你的挂单。你的账号可以使用社区市场吗？ | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:869 | Someone is signing in to your account. Check the Steam Mobile app. | 有人正在登录你的账户。请检查 Steam 手机应用。 | 有人正在登录你的账号。请检查 Steam 手机应用。 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:876 | Choose an account to sign in. | 选择要登录的账户。 | 选择要登录的账号。 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:877 | Add account | 添加账户 | 添加账号 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:878 | Sign in with account name | 使用账户名称登录 | 使用账号名称登录 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:1044 | Account details | 账户明细 | 账号详情 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:1066 | Protects your account with codes from the Steam Mobile app | 使用 Steam 手机应用生成的验证码保护你的账户 | 使用 Steam 手机应用生成的验证码保护你的账号 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:1069 | See and remove devices signed in to your account | 查看和移除已登录你账户的设备 | 查看和移除登录过此账号的设备 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:1073 | Saved sign-in for this account is stored on this PC | 此账户的登录信息已保存在这台电脑上 | 此账号的登录信息已保存在这台电脑上 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:1091 | Sign out of account | 退出当前账户 | 退出当前账号 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:2436 | Quick Access | 快捷菜单 | 快速访问 | 同一项目入口统一为“快速访问”。 |
| zh-CN.toml:2749 | Power, cooling, controller calibration and game profiles | 电源、散热、手柄校准和游戏配置 | 电源、散热、控制器校准和游戏配置 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:2819 | This Proton build may disable Steam Input on Wayland. Your controller settings take priority. | 这个版本的 Proton 在 Wayland 下可能会关闭 Steam 输入。优先保留你的手柄设置。 | 此版本的 Proton 可能在 Wayland 下关闭 Steam 输入。以你的控制器设置为准。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:2821 | Skip slide animations for the main and quick access menus, including in games. | 跳过主菜单和快捷菜单的滑动动画，游戏中也生效。 | 跳过主菜单和快速访问菜单的滑动动画，游戏内也生效。 | 同一项目入口统一为“快速访问”。 |
| zh-CN.toml:2987 | Controller disconnected. Return to settings and select it again. | 手柄已断开，请返回设置重新选择。 | 控制器已断开。请返回设置重新选择。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:2988 | Controller input test | 手柄输入测试 | 控制器输入测试 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:2999 | Waiting for controller data… | 正在等候手柄输入数据… | 等待控制器输入数据… | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3272 | All controller types are off in Controller settings. | 手柄设置中已关闭所有手柄类型。 | 控制器设置中已关闭所有控制器类型。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3273 | Allowed controller types · {types} | 允许的手柄类型 · {types} | 允许的控制器类型 · {types} | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3551 | Controller identity unavailable | 无法识别手柄 | 无法识别控制器 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3677 | Soundtracks are downloaded in Steam. Aurora only browses their files. | 原声带请在 Steam 中下载；Aurora 仅用于浏览其文件。 | 请在 Steam 下载原声音轨。Aurora 仅浏览其文件。 | 与商店资源类别及同包其他 7 条一致。 |
| zh-CN.toml:3838 | Steam Input is off for this game. Direct controller input is used instead of saved layouts. | 此游戏已关闭 Steam Input。将使用手柄原生输入，已保存的布局偏好不会生效。 | 此游戏已关闭 Steam Input，改用控制器直接输入，不使用已保存的布局。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3839 | Steam Input is enabled for this game, but all controller types are off in Controller settings. | 此游戏已启用 Steam Input，但手柄设置中已关闭所有手柄类型。 | 此游戏已启用 Steam Input，但控制器设置中已关闭所有控制器类型。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3840 | All controller types are off in Controller settings. Saved layouts are inactive. | 手柄设置中已关闭所有手柄类型，已保存的布局偏好暂不生效。 | 控制器设置中已关闭所有控制器类型，已保存的布局不生效。 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:3879 | FPS limit | 帧率上限 | 帧率限制 | 帧率控制项用功能名，不是监测数据。 |
| zh-CN.toml:3882 | Performance overlay | 性能叠加层 | 性能叠层 | 同一 HUD 控件用同一术语。 |
| zh-CN.toml:4004 | Per-controller calibration | 按手柄单独校准 | 按控制器分别校准 | 通用控制器或对应的设置页，不限于游戏手柄。 |
| zh-CN.toml:4167 | Performance overlay level | 性能浮层级别 | 性能叠层级别 | 同一 HUD 控件用同一术语。 |
| zh-CN.toml:4255 | Scaling mode | 画面缩放模式 | 缩放模式 | 同一控件省去冗词；显示缩放另行区分。 |
| zh-CN.toml:4746 | Require your Family View PIN after waking the handheld from sleep. | 从休眠唤醒掌机时需要输入锁屏 PIN 码。 | 掌机从睡眠中唤醒后，须输入家庭监护 PIN 码。 | 掌机唤醒不是硬件深睡；保留 Family View 的作用域。 |
| zh-CN.toml:4821 | Account cloud quota | 账户云存储配额 | 账号云存储配额 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:4826 | Cloud action unavailable. Check the account, connection and installed copy. | 无法执行云存储操作。请检查账户、网络连接和已安装的游戏副本。 | 无法执行云存储操作。请检查账号、网络连接和已安装的游戏副本。 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:4839 | No current account data | 没有当前账户的数据 | 没有当前账号的数据 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |
| zh-CN.toml:4845 | Steam reports usage and limits per game; no account total is available here. | Steam 按游戏提供用量和配额，此处没有可用的账户总额。 | Steam 按游戏统计用量和配额，不提供整个账号的合计值。 | 同一登录身份与 Account 对齐；不涉及金钱账户。 |

## 4. 只在中文和英文之间切换的可见文案

目录里出现英文不等于有漏翻。这里从所有 **200 个 .rs／276,224 源文件行** 中识别相邻中英文分支或标签对，再核查显示路径。候选为 222 处；排除时区 6 处（settings.rs:1496 运行时查表）和向导卡片 19 处（settings/controller.rs:295 运行时查表），保留 **197 处、166 个不同键**。控制器标签的二选一实现见 screens/controller_layout.rs:35、settings/pad_details.rs:23、settings/pad_test.rs:128；通知有例如 quick_access.rs:2968–2972，录制原因会通过 quick_access.rs:2963–2965 的 rows.note 显示。相同键多处一起改；一列保留全部命中。已有键采用基线值（若另列术语修订，以逐键表为准）。

| 源码位置 | 建议英文 key | zh-CN | es | fr | ru | 落地方法 |
| --- | --- | --- | --- | --- | --- | --- |
| profile.rs:127 | Write a comment before posting | 请输入评论内容后再发布 | Escribe un comentario antes de publicarlo | Saisissez un commentaire avant de le publier | Введите комментарий перед публикацией | 新键 |
| profile.rs:132 | Comment must be 1000 characters or fewer | 评论内容不能超过 1000 个字符 | El comentario no puede superar los 1000 caracteres | Le commentaire ne doit pas dépasser 1000 caractères | Комментарий не должен превышать 1000 символов | 新键 |
| profile.rs:757 | No additional badge details available | 该徽章没有更多详情 | No hay más detalles sobre la insignia | Aucune autre information sur ce badge | Других сведений о значке нет | 新键 |
| quick_access.rs:2971 | Saving recording clip… | 正在保存录像片段… | Guardando el clip… | Enregistrement de l’extrait… | Сохранение клипа… | 新键 |
| quick_access/decky/management.rs:2115 | Reset quarantine & retry | 解除隔离并重试 | Quitar la cuarentena y reintentar | Lever la quarantaine et réessayer | Снять карантин и повторить | 新键 |
| quick_access/framegen_status.rs:390 | Off · Virtual output | 已关闭 · 虚拟输出（非硬件直出） | Desactivado · Salida virtual | Désactivé · Sortie virtuelle | Выкл. · Виртуальный выход | 新键 |
| quick_access/framegen_status.rs:397 | LSFG-VK ready (off) · Virtual output | LSFG-VK 已就绪（未启用）· 虚拟输出（非硬件直出） | LSFG-VK listo (desactivado) · Salida virtual | LSFG-VK prêt (désactivé) · Sortie virtuelle | LSFG-VK готов (выкл.) · Виртуальный выход | 新键 |
| quick_access/framegen_status.rs:411 | LSFG-VK unavailable · Virtual output | LSFG-VK 不可用 · 虚拟输出（非硬件直出） | LSFG-VK no disponible · Salida virtual | LSFG-VK indisponible · Sortie virtuelle | LSFG-VK недоступен · Виртуальный выход | 新键 |
| quick_access/framegen_status.rs:422 | Off · Status unknown / no feedback | 已关闭 · 状态未知/无反馈 | Desactivado · Estado desconocido o sin respuesta | Désactivé · État inconnu ou sans réponse | Выкл. · Состояние неизвестно или нет ответа | 新键 |
| quick_access/framegen_status.rs:429 | LSFG-VK ready (off) · Status unknown / no feedback | LSFG-VK 已就绪（未启用）· 状态未知/无反馈 | LSFG-VK listo (desactivado) · Estado desconocido o sin respuesta | LSFG-VK prêt (désactivé) · État inconnu ou sans réponse | LSFG-VK готов (выкл.) · Состояние неизвестно или нет ответа | 新键 |
| quick_access/framegen_status.rs:437 | LSFG-VK unavailable · Status unknown / no feedback | LSFG-VK 不可用 · 状态未知/无反馈 | LSFG-VK no disponible · Estado desconocido o sin respuesta | LSFG-VK indisponible · État inconnu ou sans réponse | LSFG-VK недоступен · Состояние неизвестно или нет ответа | 新键 |
| quick_access/perf_status.rs:1376 | Status unknown / no feedback | 状态未知/无反馈 | Estado desconocido o sin respuesta | État inconnu ou sans réponse | Состояние неизвестно или нет ответа | 新键 |
| screens.rs:941 | Added to Favorites | 已添加到收藏 | Añadido a favoritos | Ajouté aux favoris | Добавлено в избранное | 新键 |
| screens.rs:945 | Removed from Favorites | 已从收藏中移除 | Eliminado de favoritos | Retiré des favoris | Удалено из избранного | 新键 |
| screens/chat_history.rs:169 | Today | 今天 | Hoy | Aujourd'hui | Сегодня | 复用现有键；切断二选一 |
| screens/chat_history.rs:172 | Yesterday | 昨天 | Ayer | Hier | Вчера | 复用现有键；切断二选一 |
| screens/chat_history.rs:315 | Message preview hidden | 已隐藏消息内容 | Vista previa del mensaje oculta | Aperçu du message masqué | Предпросмотр сообщения скрыт | 新键 |
| screens/chat_history.rs:403 | Type a message before sending | 请输入消息后再发送 | Escribe un mensaje antes de enviarlo | Saisissez un message avant de l’envoyer | Введите сообщение перед отправкой | 新键 |
| screens/controller_gap9.rs:39 | Change command | 设置主指令 | Cambiar comando | Changer la commande | Изменить команду | 新键 |
| screens/controller_gap9.rs:41 | Rename command | 重命名指令 | Renombrar comando | Renommer la commande | Переименовать команду | 新键 |
| screens/controller_gap9.rs:42 | Unavailable | 不可用 | No disponible | Indisponible | Недоступно | 复用现有键；切断二选一 |
| screens/controller_gap9.rs:44 | Remove primary command | 移除主指令 | Quitar comando principal | Retirer la commande principale | Удалить основную команду | 新键 |
| screens/controller_gap9.rs:45 | Restore simple R5 mapping | 恢复简单 R5 映射 | Restaurar la asignación simple de R5 | Rétablir l’affectation simple de R5 | Восстановить простое назначение R5 | 新键 |
| screens/controller_gap9.rs:47 | Add / edit subcommand | 添加或编辑子指令 | Añadir o editar subcomando | Ajouter ou modifier une sous-commande | Добавить или изменить подкоманду | 新键 |
| screens/controller_gap9.rs:50; screens/controller_layout.rs:999 | Edit multi-binding timing | 编辑多重绑定时机 | Editar los tiempos de la asignación múltiple | Modifier la temporisation de l’affectation multiple | Настроить время нескольких назначений | 新键 |
| screens/controller_gap9.rs:51 | Cancel | 取消 | Cancelar | Annuler | Отмена | 复用现有键；切断二选一 |
| screens/controller_gap9.rs:157 | Could not save; previous binding unchanged. | 保存失败，原有绑定未改变。 | No se pudo guardar. La asignación anterior no ha cambiado. | Échec de l’enregistrement. L’affectation précédente reste inchangée. | Не удалось сохранить. Предыдущее назначение не изменено. | 新键 |
| screens/controller_layout.rs:95; settings/pad_test.rs:142; system/audio_mixer.rs:159 | Off | 关闭 | Desactivado | Désactivé | Выкл. | 复用现有键；切断二选一 |
| screens/controller_layout.rs:96; settings/pad_test.rs:143 | As Right Stick | 映射为右摇杆 | Como stick derecho | Comme stick droit | Как правый стик | 新键 |
| screens/controller_layout.rs:97; settings/pad_test.rs:145 | As Mouse | 映射为鼠标 | Como ratón | Comme souris | Как мышь | 新键 |
| screens/controller_layout.rs:124 | Linear | 线性 | Linear | Linear | Linear | 复用现有键；切断二选一 |
| screens/controller_layout.rs:125 | Relaxed | 柔和 | Suave | Souple | Плавная | 新键 |
| screens/controller_layout.rs:126 | Aggressive | 灵敏 | Agresiva | Agressive | Резкая | 新键 |
| screens/controller_layout.rs:127 | Hair Trigger | 微动扳机 | Gatillo de recorrido corto | Gâchette à course courte | Короткий ход курка | 新键 |
| screens/controller_layout.rs:236 | Off (4-8 slots) | 关闭（4–8 个槽位） | Desactivado (4–8 espacios) | Désactivé (4 à 8 emplacements) | Выкл. (4–8 ячеек) | 新键 |
| screens/controller_layout.rs:528 | Toggle | 切换 | Alternar | Basculer | Переключать | 新键 |
| screens/controller_layout.rs:537; screens/controller_layout.rs:557; screens/controller_layout.rs:567; screens/controller_layout.rs:586; screens/controller_layout.rs:602; screens/controller_layout.rs:639; screens/controller_layout.rs:669 | Cycle | 切换 | Cambiar en ciclo | Faire défiler | Переключать по кругу | 新键 |
| screens/controller_layout.rs:545 | Directional Pad | 方向键 | Cruceta | Croix directionnelle | Крестовина | 新键 |
| screens/controller_layout.rs:546 | 8-Way Standard | 八向标准 | Estándar de 8 direcciones | Standard à 8 directions | Стандартный, 8 направлений | 新键 |
| screens/controller_layout.rs:555; screens/controller_layout.rs:2901 | Trigger response curve | 扳机响应曲线 | Curva de respuesta del gatillo | Courbe de réponse de la gâchette | Кривая отклика курка | 新键 |
| screens/controller_layout.rs:565; screens/controller_layout.rs:2885 | Stick deadzone | 摇杆死区 | Zona muerta del stick | Zone morte du stick | Мёртвая зона стика | 新键 |
| screens/controller_layout.rs:573 | Left Rear Upper | 左背上键 | Trasero superior izquierdo | Arrière gauche supérieur | Слева сзади сверху | 新键 |
| screens/controller_layout.rs:574 | Right Rear Upper | 右背上键 | Trasero superior derecho | Arrière droit supérieur | Справа сзади сверху | 新键 |
| screens/controller_layout.rs:575 | Left Rear Lower | 左背下键 | Trasero inferior izquierdo | Arrière gauche inférieur | Слева сзади снизу | 新键 |
| screens/controller_layout.rs:576 | Right Rear Lower | 右背下键 | Trasero inferior derecho | Arrière droit inférieur | Справа сзади снизу | 新键 |
| screens/controller_layout.rs:586 | Edit commands | 编辑指令 | Editar comandos | Modifier les commandes | Изменить команды | 新键 |
| screens/controller_layout.rs:600; screens/controller_layout.rs:2070; screens/controller_layout.rs:2868 | Gyro behavior | 陀螺仪行为 | Comportamiento del giroscopio | Comportement du gyroscope | Поведение гироскопа | 复用现有键；切断二选一 |
| screens/controller_layout.rs:612; screens/controller_layout.rs:2852 | Active Action Set | 当前操作集 | Conjunto de acciones activo | Ensemble d’actions actif | Активный набор действий | 新键 |
| screens/controller_layout.rs:623; screens/controller_layout.rs:653 | 4-8 slots | 4-8 槽位 | 4–8 espacios | 4 à 8 emplacements | 4–8 ячеек | 新键 |
| screens/controller_layout.rs:731; screens/controller_layout.rs:2009; screens/controller_layout.rs:2327 | None | 无 | Ninguno | Aucun | Нет | 复用现有键；切断二选一 |
| screens/controller_layout.rs:800 | Could not read layout snapshots or their format is unsupported. The file was not overwritten. | 布局快照无法读取，或文件格式不受支持。原文件未被覆盖。 | No se pudieron leer las instantáneas o su formato no es compatible. El archivo no se ha sobrescrito. | Lecture impossible ou format d’instantané non pris en charge. Le fichier n’a pas été écrasé. | Не удалось прочитать снимки раскладки, либо их формат не поддерживается. Файл не перезаписан. | 新键 |
| screens/controller_layout.rs:804 | This layout snapshot could not be applied. Nothing was saved. | 无法应用此布局快照，未保存任何更改。 | No se pudo aplicar esta instantánea de la configuración. No se ha guardado nada. | Impossible d’appliquer cet instantané de la configuration. Rien n’a été enregistré. | Не удалось применить снимок раскладки. Ничего не сохранено. | 新键 |
| screens/controller_layout.rs:808 | Could not save layout snapshots. You can retry. | 无法保存布局快照，可以重试。 | No se pudieron guardar las instantáneas. Puedes reintentarlo. | Impossible d’enregistrer les instantanés. Vous pouvez réessayer. | Не удалось сохранить снимки раскладки. Можно повторить попытку. | 新键 |
| screens/controller_layout.rs:915 | LT / RT: not bindable | LT / RT：不支持绑定 | LT/RT: no se pueden asignar | LT/RT : non assignables | LT/RT: назначение недоступно | 新键 |
| screens/controller_layout.rs:961 | Regular press | 普通按压 | Pulsación normal | Appui normal | Обычное нажатие | 新键 |
| screens/controller_layout.rs:962 | Double press (300 ms) | 双击（300 毫秒） | Doble pulsación (300 ms) | Double appui (300 ms) | Двойное нажатие (300 мс) | 新键 |
| screens/controller_layout.rs:963 | Long press (500 ms) | 长按（500 毫秒） | Pulsación larga (500 ms) | Appui prolongé (500 ms) | Долгое нажатие (500 мс) | 新键 |
| screens/controller_layout.rs:964 | Start press | 开始按压 | Al pulsar | Au début de l’appui | В момент нажатия | 新键 |
| screens/controller_layout.rs:965 | Release press | 释放按压 | Al soltar | Au relâchement | При отпускании | 新键 |
| screens/controller_layout.rs:966 | Chord: LB + R5 | 组合键：LB + R5 | Combinación: LB + R5 | Combinaison : LB + R5 | Сочетание: LB + R5 | 新键 |
| screens/controller_layout.rs:984; screens/controller_layout.rs:2216 | Select R5 command | 为 R5 选择指令 | Seleccionar comando de R5 | Choisir la commande de R5 | Выбрать команду R5 | 新键 |
| screens/controller_layout.rs:989; screens/controller_layout.rs:2217 | Press type | 按压方式 | Tipo de pulsación | Type d’appui | Тип нажатия | 新键 |
| screens/controller_layout.rs:994 | Add/edit subcommand | 添加或编辑子指令 | Añadir o editar subcomando | Ajouter ou modifier une sous-commande | Добавить или изменить подкоманду | 新键 |
| screens/controller_layout.rs:1011 | Restore previous simple R5 mapping | 恢复原来的简单 R5 映射 | Restaurar la asignación simple anterior de R5 | Rétablir l’affectation simple précédente de R5 | Восстановить предыдущее простое назначение R5 | 新键 |
| screens/controller_layout.rs:1025; screens/gap11_r5.rs:346; screens/gap11_r5.rs:600 | Unbound | 不绑定 | Sin asignar | Non assigné | Не назначено | 新键 |
| screens/controller_layout.rs:1030; screens/controller_layout.rs:1048 | Selected | 已选择 | Seleccionado | Sélectionné | Выбрано | 复用现有键；切断二选一 |
| screens/controller_layout.rs:1058 | Primary start: earlier | 主指令开始：提前 | Inicio del principal: antes | Début de la commande principale : avancer | Основная команда: начать раньше | 新键 |
| screens/controller_layout.rs:1063 | Primary start: later | 主指令开始：延后 | Inicio del principal: después | Début de la commande principale : retarder | Основная команда: начать позже | 新键 |
| screens/controller_layout.rs:1068 | Primary duration: shorter | 主指令持续：缩短 | Duración del principal: acortar | Durée de la commande principale : raccourcir | Основная команда: сократить | 新键 |
| screens/controller_layout.rs:1073 | Primary duration: longer | 主指令持续：延长 | Duración del principal: alargar | Durée de la commande principale : allonger | Основная команда: продлить | 新键 |
| screens/controller_layout.rs:1078 | Subcommand start: earlier | 子指令开始：提前 | Inicio del subcomando: antes | Début de la sous-commande : avancer | Подкоманда: начать раньше | 新键 |
| screens/controller_layout.rs:1083 | Subcommand start: later | 子指令开始：延后 | Inicio del subcomando: después | Début de la sous-commande : retarder | Подкоманда: начать позже | 新键 |
| screens/controller_layout.rs:1088 | Subcommand duration: shorter | 子指令持续：缩短 | Duración del subcomando: acortar | Durée de la sous-commande : raccourcir | Подкоманда: сократить | 新键 |
| screens/controller_layout.rs:1093 | Subcommand duration: longer | 子指令持续：延长 | Duración del subcomando: alargar | Durée de la sous-commande : allonger | Подкоманда: продлить | 新键 |
| screens/controller_layout.rs:1172 | Primary | 主指令 | Principal | Principale | Основная | 新键 |
| screens/controller_layout.rs:1173; screens/gap11_r5.rs:343; screens/gap11_r5.rs:597 | Sub | 子指令 | Secundario | Secondaire | Дополнительная | 新键 |
| screens/controller_layout.rs:2009; screens/controller_layout.rs:2328 | As mouse | 作鼠标用 | Como ratón | Comme souris | Как мышь | 新键 |
| screens/controller_layout.rs:2009 | Use template mode | 使用模板行为 | Usar modo de plantilla | Utiliser le mode modèle | Использовать режим шаблона | 新键 |
| screens/controller_layout.rs:2019 | Settings changed or could not be saved. Go back and reopen. | 设置已更改或无法保存，请返回后重开。 | Los ajustes cambiaron o no pudieron guardarse. Vuelve atrás y abre la pantalla de nuevo. | Les réglages ont changé ou n’ont pas pu être enregistrés. Revenez en arrière et rouvrez cet écran. | Настройки изменились или не сохранились. Вернитесь и откройте экран снова. | 新键 |
| screens/controller_layout.rs:2072 | Choose how this game uses motion input. | 选择这个游戏使用陀螺仪输入的方式。 | Elige cómo usa este juego la entrada de movimiento. | Choisissez comment ce jeu utilise la détection de mouvement. | Выберите, как игра использует управление движением. | 新键 |
| screens/controller_layout.rs:2080 | OK | 确定 | Aceptar | OK | ОК | 复用现有键；切断二选一 |
| screens/controller_layout.rs:2101 | Gyro setting was not saved. | 陀螺仪设置未保存。 | No se guardó el ajuste del giroscopio. | Le réglage du gyroscope n’a pas été enregistré. | Настройка гироскопа не сохранена. | 新键 |
| screens/controller_layout.rs:2215 | R5 commands | R5 指令 | Comandos de R5 | Commandes de R5 | Команды R5 | 新键 |
| screens/controller_layout.rs:2218 | Select a gamepad subcommand | 选择手柄子指令 | Seleccionar un subcomando del mando | Choisir une sous-commande de manette | Выбрать подкоманду геймпада | 新键 |
| screens/controller_layout.rs:2219; screens/gap11_r5.rs:475 | Multi-binding timing | 多重绑定时机 | Tiempos de la asignación múltiple | Temporisation de l’affectation multiple | Время нескольких назначений | 新键 |
| screens/controller_layout.rs:2222 | Per-game virtual gamepad mapping; no keyboard output. | 本游戏的虚拟手柄映射，不发送键盘按键。 | Asignación del mando virtual por juego, sin salida de teclado. | Affectation de la manette virtuelle propre au jeu, sans sortie clavier. | Настройка виртуального геймпада для игры, без ввода с клавиатуры. | 新键 |
| screens/controller_layout.rs:2225 | Times are relative to activation. Held commands stop on release. | 时间相对于触发点；持续按压类指令松开即停止。 | Los tiempos se miden desde la activación. Los comandos mantenidos terminan al soltar. | Les durées partent de l’activation. Les commandes maintenues cessent au relâchement. | Время отсчитывается от активации. Удерживаемые команды прекращаются при отпускании. | 新键 |
| screens/controller_layout.rs:2230 | Primary duration 0 = original hold or pulse. | 主指令持续 0 毫秒表示沿用按压或单次触发。 | Duración principal 0: se conserva la pulsación o el pulso original. | Durée principale à 0 : maintien ou impulsion d’origine. | Нулевая длительность основной команды сохраняет исходное удержание или импульс. | 新键 |
| screens/controller_layout.rs:2233 | Could not save; the previous binding is unchanged. | 保存失败，原有绑定未改变。 | No se pudo guardar. Se conserva la asignación anterior. | Échec de l’enregistrement. L’affectation précédente reste inchangée. | Не удалось сохранить. Предыдущее назначение не изменено. | 新键 |
| screens/controller_layout.rs:2238; screens/gap11_r5.rs:117 | Keyboard preview | 键盘预览 | Vista previa del teclado | Aperçu du clavier | Предпросмотр клавиатуры | 新键 |
| screens/controller_layout.rs:2238 | Not an output binding | 不绑定或发送按键 | No es una asignación de salida | Ce n’est pas une affectation de sortie | Не является выходным назначением | 新键 |
| screens/controller_layout.rs:2300 | Layout snapshot saved. The game's current controller bindings were not changed. | 布局快照已保存。游戏当前的手柄映射没有改变。 | Instantánea guardada. No se han cambiado las asignaciones actuales del mando para este juego. | Instantané enregistré. Les affectations actuelles de la manette pour ce jeu restent inchangées. | Снимок раскладки сохранён. Текущие назначения геймпада для игры не изменены. | 新键 |
| screens/controller_layout.rs:2304 | Reverted to previous controller template snapshot. | 已还原为上一个控制器模板快照。 | Se ha restaurado la instantánea anterior de la plantilla del mando. | L’instantané précédent du modèle de manette a été rétabli. | Восстановлен предыдущий снимок шаблона геймпада. | 新键 |
| screens/controller_layout.rs:2323 | Right trackpad – local layout preference, not device settings. | 右触控板：仅编辑本地布局偏好，不更改设备设置。 | Panel táctil derecho: preferencia local de la configuración, no del dispositivo. | Pavé tactile droit : préférence locale de configuration, pas un réglage de l’appareil. | Правый трекпад: локальная настройка раскладки, а не устройства. | 新键 |
| screens/controller_layout.rs:2329 | Joystick camera | 摇杆镜头 | Cámara con stick | Caméra au stick | Камера на стике | 新键 |
| screens/controller_layout.rs:2330 | Directional pad | 方向键 | Cruceta | Croix directionnelle | Крестовина | 新键 |
| screens/controller_layout.rs:2331 | Scroll wheel | 鼠标滚轮 | Rueda del ratón | Molette de la souris | Колесо прокрутки | 复用现有键；切断二选一 |
| screens/controller_layout.rs:2332 | Game default | 游戏默认 | Predeterminado del juego | Valeur par défaut du jeu | По умолчанию для игры | 新键 |
| screens/controller_layout.rs:2333 | Custom layout behavior | 自定义布局行为 | Comportamiento personalizado | Comportement personnalisé de la configuration | Пользовательское поведение раскладки | 新键 |
| screens/controller_layout.rs:2336 | Right trackpad behavior | 右触控板行为 | Comportamiento del panel táctil derecho | Comportement du pavé tactile droit | Режим правого трекпада | 新键 |
| screens/controller_layout.rs:2337 | Right trackpad sensitivity | 右触控板灵敏度 | Sensibilidad del panel táctil derecho | Sensibilité du pavé tactile droit | Чувствительность правого трекпада | 新键 |
| screens/controller_layout.rs:2613 | Edit R5 commands | 编辑 R5 指令 | Editar comandos de R5 | Modifier les commandes de R5 | Изменить команды R5 | 新键 |
| screens/controller_layout.rs:2981 | Steam Deck templates (7) | Steam Deck 内置模板（7 套） | Plantillas de Steam Deck (7) | Modèles Steam Deck (7) | Шаблоны Steam Deck (7) | 新键 |
| screens/controller_layout.rs:3122 | Built-in Steam Deck controller templates. Snapshots are for preview only and do not change the game's current controller bindings. | Steam Deck 内置控制器模板。快照仅供预览，不会改变游戏当前的手柄映射。 | Plantillas de mando integradas de Steam Deck. Las instantáneas son solo vistas previas y no cambian las asignaciones actuales del juego. | Modèles de manette Steam Deck intégrés. Les instantanés servent uniquement à l’aperçu et ne modifient pas les affectations actuelles du jeu. | Встроенные шаблоны геймпада Steam Deck. Снимки служат только для просмотра и не меняют текущие назначения игры. | 新键 |
| screens/controller_layout.rs:3142 | Revert previous template snapshot | 还原上一个模板快照 | Restaurar la instantánea de la plantilla anterior | Rétablir l’instantané précédent du modèle | Восстановить предыдущий снимок шаблона | 新键 |
| screens/controller_layout.rs:3197 | Saving this snapshot does not change the game's current controller bindings. | 保存此快照不会改变游戏当前的手柄映射。 | Guardar esta instantánea no cambia las asignaciones actuales del mando para este juego. | Enregistrer cet instantané ne modifie pas les affectations actuelles de la manette pour ce jeu. | Сохранение снимка не меняет текущие назначения геймпада для игры. | 新键 |
| screens/controller_layout.rs:3208 | Save layout snapshot | 保存布局快照 | Guardar instantánea de la configuración | Enregistrer un instantané de la configuration | Сохранить снимок раскладки | 新键 |
| screens/controller_layout/gap10_press.rs:174 | R5 command | R5 主指令 | Comando de R5 | Commande de R5 | Команда R5 | 新键 |
| screens/controller_layout/gap10_press.rs:175 | Subcommand | 子指令 | Subcomando | Sous-commande | Подкоманда | 新键 |
| screens/controller_layout/gap10_press.rs:177 | Primary / secondary start | 主指令 / 子指令开始时间 | Inicio principal/secundario | Début principal/secondaire | Начало основной/дополнительной команды | 新键 |
| screens/controller_layout/gap10_press.rs:194 | Not saved; the binding is unchanged. | 未保存，原绑定未改变。 | No se ha guardado. La asignación no ha cambiado. | Non enregistré. L’affectation reste inchangée. | Не сохранено. Назначение не изменено. | 新键 |
| screens/controller_layout/gap10_press.rs:223 | Back to R5 commands | 返回 R5 指令 | Volver a los comandos de R5 | Revenir aux commandes de R5 | Вернуться к командам R5 | 新键 |
| screens/controller_layout/view_only.rs:71 | Saved layout. Runtime bindings not verified. | 已保存的布局，未核实游戏内实际绑定。 | Configuración guardada. Asignaciones en ejecución sin verificar. | Configuration enregistrée. Les affectations en cours d’exécution n’ont pas été vérifiées. | Раскладка сохранена. Действующие назначения не проверены. | 新键 |
| screens/controller_view.rs:133 | Layout not resolved from the available cache. | 现有缓存中未解析此布局。 | No se pudo determinar la configuración a partir de la caché disponible. | Le cache disponible ne permet pas d’identifier la configuration. | Не удалось определить раскладку по имеющемуся кэшу. | 新键 |
| screens/gap11_r5.rs:105 | Gamepad | 手柄 | Mando | Manette | Геймпад | 复用现有键；切断二选一 |
| screens/gap11_r5.rs:125 | Preview a keyboard command for R5 | 为 R5 预览键盘指令 | Vista previa de un comando de teclado para R5 | Afficher l’aperçu d’une commande clavier pour R5 | Предпросмотр команды клавиатуры для R5 | 新键 |
| screens/gap11_r5.rs:144 | Space | 空格 | Espacio | Espace | Пробел | 复用现有键；切断二选一 |
| screens/gap11_r5.rs:169 | Preview | 预览 | Vista previa | Aperçu | Предпросмотр | 复用现有键；切断二选一 |
| screens/gap11_r5.rs:170 | Not bound or sent | 未绑定，也不发送按键 | No se asigna ni se envía | Ni affecté ni envoyé | Не назначается и не отправляется | 新键 |
| screens/gap11_r5.rs:173 | Preview only. R5 currently sends gamepad commands, not keyboard output. | 仅预览。R5 当前仅支持手柄指令，不会绑定或发送键盘按键。 | Solo vista previa. R5 envía comandos de mando, no de teclado. | Aperçu uniquement. R5 envoie actuellement des commandes de manette, pas de clavier. | Только предпросмотр. R5 отправляет команды геймпада, а не клавиатуры. | 新键 |
| screens/gap11_r5.rs:315 | Down | 按下 | Abajo | Bas | Вниз | 新键 |
| screens/gap11_r5.rs:327 | Release | 发行时间 | Lanzamiento | Sortie | Выход | 复用现有键；切断二选一 |
| screens/gap11_r5.rs:341; screens/gap11_r5.rs:595 | Main | 主 | Principal | Principale | Основная | 新键 |
| screens/gap11_r5.rs:466 | Back | 后退 | Atrás | Précédent | Назад | 复用现有键；切断二选一 |
| screens/gap11_r5.rs:486 | No bound commands. Select a primary or subcommand below. | 尚未绑定指令。可在下方选择主指令或子指令。 | No hay comandos asignados. Selecciona abajo un comando principal o secundario. | Aucune commande affectée. Choisissez ci-dessous une commande principale ou secondaire. | Команды не назначены. Выберите ниже основную команду или подкоманду. | 新键 |
| screens/gap11_r5.rs:490 | One command is bound. Its delay and duration are shown below. | 当前只绑定了一条指令。下方显示其延迟和持续时间。 | Hay un comando asignado. Abajo se muestran su retardo y duración. | Une commande est affectée. Son délai et sa durée figurent ci-dessous. | Назначена одна команда. Ниже указаны её задержка и длительность. | 新键 |
| screens/gap11_r5.rs:494 | Two commands share the same press. Each lane uses its own timing. | 两条指令共享同一次按压，各自的时间在下方分轨显示。 | Dos comandos comparten la pulsación y cada uno tiene sus propios tiempos. | Deux commandes partagent le même appui, chacune avec sa temporisation. | На одно нажатие назначены две команды, у каждой своё время. | 新键 |
| screens/gap11_r5.rs:509 | Timeline | 时间轴 | Cronología | Chronologie | Шкала времени | 新键 |
| screens/gap11_r5.rs:516 | Preview starts at the second press of a valid double press. | 预览从有效双击的第二次按下开始。 | La vista previa empieza en la segunda pulsación de un doble toque válido. | L’aperçu commence au second appui d’un double appui valide. | Предпросмотр начинается со второго нажатия в распознанном двойном нажатии. | 新键 |
| screens/gap11_r5.rs:520 | Preview assumes LB is already held. | 组合键预览假定 LB 已按住。 | La vista previa supone que LB ya está pulsado. | L’aperçu suppose que LB est déjà maintenu. | Предполагается, что LB уже удерживается. | 新键 |
| screens/gap11_r5.rs:524 | Long press activates after 500 ms. Releasing first cancels it. | 长按在 500 毫秒后触发；提前松开不触发。 | La pulsación larga se activa a los 500 ms. Si sueltas antes, se cancela. | L’appui prolongé s’active après 500 ms. Relâcher plus tôt l’annule. | Долгое нажатие срабатывает через 500 мс. Если отпустить раньше, оно отменяется. | 新键 |
| screens/gap11_r5.rs:528 | Release commands start at release, not at initial press. | 释放指令从松开时起算，而非初次按下。 | Los comandos de liberación empiezan al soltar, no al pulsar. | Les commandes de relâchement démarrent au relâchement, pas à l’appui initial. | Команды отпускания начинаются при отпускании, а не при нажатии. | 新键 |
| screens/gap11_r5.rs:532 | Each lane shows the actual command window in milliseconds. | 每条横条显示对应指令的有效时间（毫秒）。 | Cada pista muestra el intervalo real del comando en milisegundos. | Chaque piste affiche la période effective de la commande en millisecondes. | Каждая дорожка показывает фактическое время действия команды в миллисекундах. | 新键 |
| screens/gap11_r5.rs:554 | Simulated hold | 模拟按压时长 | Pulsación simulada | Maintien simulé | Имитация удержания | 新键 |
| screens/gap11_r5.rs:578 | Commands | 指令 | Comandos | Commandes | Команды | 新键 |
| screens/gap11_r5.rs:630 | Delay | 触发延迟 | Retardo | Délai | Задержка | 新键 |
| screens/gap11_r5.rs:648 | Duration | 持续时长 | Duración | Durée | Длительность | 新键 |
| screens/gap11_r5.rs:665 | Not saved; reopen to review the current binding. | 未保存。请重新查看当前绑定。 | No se ha guardado. Vuelve a abrir para revisar la asignación actual. | Non enregistré. Rouvrez cet écran pour vérifier l’affectation actuelle. | Не сохранено. Откройте экран снова, чтобы проверить текущее назначение. | 新键 |
| screens/gap11_r5.rs:670 | Primary duration 0 follows the activator. Simulated hold never changes a binding. | 主指令持续 0 表示沿用按压方式。模拟时长不会修改绑定。 | La duración principal 0 sigue al activador. Simular una pulsación no cambia la asignación. | À 0, la durée principale suit l’activateur. Le maintien simulé ne modifie aucune affectation. | При длительности 0 основная команда следует активатору. Имитация удержания не меняет назначение. | 新键 |
| settings/pad_details.rs:176 | Left/Right selects Steam Input stick response curve. | 左右键切换摇杆响应曲线（线性/舒缓/激进/宽域/超宽域）。 | Izquierda/derecha cambia la curva de respuesta del stick en Steam Input. | Gauche/droite change la courbe de réponse du stick dans Steam Input. | Влево/вправо: выбрать кривую отклика стика в Steam Input. | 新键 |
| settings/pad_details.rs:214 | Dual-stage trigger full pull | 两段式扳机全按阈值 | Pulsación completa del gatillo de dos etapas | Course complète de la gâchette à deux niveaux | Полное нажатие двухступенчатого курка | 新键 |
| settings/pad_details.rs:216 | Dual-stage trigger soft pull | 两段式扳机轻按阈值 | Pulsación parcial del gatillo de dos etapas | Course partielle de la gâchette à deux niveaux | Неполное нажатие двухступенчатого курка | 新键 |
| settings/pad_details.rs:261 | Interface haptics | 界面触感 | Respuesta háptica de la interfaz | Retour haptique de l’interface | Виброотклик интерфейса | 新键 |
| settings/pad_details.rs:305 | Left/Right reorders controller slot (P1–P4). | 左右键调整多手柄顺序（P1–P4）。 | Izquierda/derecha cambia el orden de los mandos (P1–P4). | Gauche/droite change l’ordre des manettes (P1 à P4). | Влево/вправо: изменить порядок геймпадов (P1–P4). | 新键 |
| settings/pad_details.rs:512 | Dual-stage trigger soft / full pull | 两段式扳机 轻按 / 全按阈值 | Pulsación parcial/completa del gatillo de dos etapas | Course partielle/complète de la gâchette à deux niveaux | Неполное/полное нажатие двухступенчатого курка | 新键 |
| settings/pad_details.rs:519 | Multi-pad order (P1–P4) | 多手柄槽位顺序（P1–P4） | Orden de los mandos (P1–P4) | Ordre des manettes (P1 à P4) | Порядок геймпадов (P1–P4) | 新键 |
| settings/pad_test.rs:144 | As Left Stick | 映射为左摇杆 | Como stick izquierdo | Comme stick gauche | Как левый стик | 新键 |
| settings/pad_test.rs:146 | As D-Pad | 映射为方向键 | Como cruceta | Comme croix directionnelle | Как крестовина | 新键 |
| settings/pad_test.rs:240 | No IMU sensor detected on this controller; gyro calibration unavailable. | 当前控制器未检测到陀螺仪传感器，无法进行陀螺仪校准。 | Este mando no tiene un sensor IMU detectable; no se puede calibrar el giroscopio. | Aucune centrale inertielle détectée sur cette manette. Le gyroscope ne peut pas être étalonné. | Инерциальный датчик геймпада не обнаружен. Калибровка гироскопа недоступна. | 新键 |
| settings/pad_test.rs:269; settings/pad_test.rs:959 | Gyro calibration | 陀螺仪校准 | Calibración del giroscopio | Étalonnage du gyroscope | Калибровка гироскопа | 复用现有键；切断二选一 |
| settings/pad_test.rs:278 | Unavailable (No Gyro) | 不可用（无陀螺仪） | No disponible (sin giroscopio) | Indisponible (sans gyroscope) | Недоступно (нет гироскопа) | 新键 |
| settings/pad_test.rs:315 | Left/Right switches gyro mode; open input test to sample stationary zero-drift bias. | 左右键切换陀螺仪模式；进入输入测试可执行静止零偏校准。 | Izquierda/derecha cambia el modo del giroscopio. Abre la prueba de entrada para medir la deriva en reposo. | Gauche/droite change le mode du gyroscope. Ouvrez le test des entrées pour mesurer la dérive au repos. | Влево/вправо: сменить режим гироскопа. Откройте проверку ввода и измерьте смещение в покое. | 新键 |
| settings/pad_test.rs:946 | No accessible motion controller | 未找到可读取的运动手柄 | No hay ningún mando con sensor de movimiento accesible | Aucune manette à détection de mouvement accessible | Нет доступного геймпада с датчиком движения | 新键 |
| steam_ui/detail.rs:2386 | Store screenshots | 商店截图 | Capturas de la tienda | Captures d’écran du magasin | Скриншоты из магазина | 新键 |
| system.rs:1206 | Bluetooth Audio | 蓝牙音频 | Audio Bluetooth | Audio Bluetooth | Аудио Bluetooth | 新键 |
| system.rs:1217 | Headphones | 耳机 | Auriculares | Casque | Наушники | 新键 |
| system.rs:1220 | USB Audio | USB 音频 | Audio USB | Audio USB | Аудио USB | 新键 |
| system.rs:1226 | Dummy Output | 虚拟输出 | Salida ficticia | Sortie factice | Фиктивный выход | 新键 |
| system.rs:1236 | Built-in Speakers | 内置扬声器 | Altavoces integrados | Haut-parleurs intégrés | Встроенные динамики | 新键 |
| system.rs:1245 | Audio Output | 音频输出 | Salida de audio | Sortie audio | Аудиовыход | 新键 |
| system/audio_mixer.rs:155 | High Fidelity (A2DP) | 高保真（A2DP） | Alta fidelidad (A2DP) | Haute fidélité (A2DP) | Высокое качество (A2DP) | 新键 |
| system/audio_mixer.rs:157 | Handsfree (HFP/HSP) | 免提（HFP/HSP） | Manos libres (HFP/HSP) | Mains libres (HFP/HSP) | Гарнитура (HFP/HSP) | 新键 |
| system/audio_mixer.rs:163 | Default | 默认 | Predeterminado | Par défaut | По умолчанию | 复用现有键；切断二选一 |
| system/recording.rs:215 | Recording unavailable: GStreamer pipewiresrc plugin not installed | 录制不可用：系统缺少 GStreamer pipewiresrc 插件 | Grabación no disponible: falta el complemento pipewiresrc de GStreamer. | Enregistrement indisponible : le greffon GStreamer pipewiresrc n’est pas installé. | Запись недоступна: модуль GStreamer pipewiresrc не установлен. | 新键 |
| system/recording.rs:223 | Recording unavailable: compositor lacks Wayland screencopy & pipewiresrc | 录制不可用：当前桌面不支持 Wayland 录屏且缺少 pipewiresrc 插件 | Grabación no disponible: el compositor no admite ni captura Wayland ni pipewiresrc. | Enregistrement indisponible : le compositeur ne propose ni capture Wayland ni pipewiresrc. | Запись недоступна: композитор не поддерживает захват Wayland и pipewiresrc. | 新键 |
| system/recording.rs:289 | Recording process exited unexpectedly | 录制进程异常退出，当前设备无法采集画面 | El proceso de grabación terminó de forma inesperada. | Le processus d’enregistrement s’est arrêté de manière inattendue. | Процесс записи неожиданно завершился. | 新键 |

### 相邻字面配对抓不到的分支：OSK、HUD、HDR

osk_prefs.rs:75–79、112–115、164–168 对非简中语言返回英文名；steam_ui/settings_osk_position_dropdown.rs:46、57 直接消费该方法。perf_hud_layout.rs:125–130 把非简中全部映射为 HudLocale::En。迁移时不要在静态表的 const fn 中硬塞动态查表；可保留键/枚举，在绘制边界查表。CPU、GPU、RAM、VRAM 不作为漏翻。

| 位置 | 建议英文 key | zh-CN | es | fr | ru |
| --- | --- | --- | --- | --- | --- |
| quick_access.rs:3087 | Night Mode paused while HDR is active. | HDR 启用时，夜间模式暂停。 | El modo nocturno se pausa mientras HDR está activo. | Le mode nuit est suspendu lorsque le HDR est actif. | Ночной режим приостановлен, пока включён HDR. |
| osk_prefs.rs:59 | Steam Deck Default | Steam Deck 默认 | Predeterminado de Steam Deck | Par défaut sur Steam Deck | По умолчанию для Steam Deck |
| osk_prefs.rs:60 | Night Shift | 夜间护眼 | Modo nocturno | Mode nuit | Ночной режим |
| osk_prefs.rs:61 | High Contrast | 高对比度 | Alto contraste | Contraste élevé | Высокая контрастность |
| osk_prefs.rs:62 | Odin Dark | Odin 深色 | Odin oscuro | Odin sombre | Тёмная Odin |
| osk_prefs.rs:97 | Auto (Avoid Focus) | 自动避让输入框 | Automático (evitar el campo activo) | Auto (éviter le champ actif) | Авто (не закрывать поле ввода) |
| osk_prefs.rs:98 | Dock Bottom | 停靠底部 | Acoplar abajo | Ancrer en bas | Закрепить снизу |
| osk_prefs.rs:99 | Dock Top | 停靠顶部 | Acoplar arriba | Ancrer en haut | Закрепить сверху |
| osk_prefs.rs:150 | Chinese (Pinyin) | 中文（拼音） | Chino (pinyin) | Chinois (pinyin) | Китайский (пиньинь) |
| osk_prefs.rs:151 | English (US QWERTY) | 英语（美式 QWERTY） | Inglés (QWERTY de EE. UU.) | Anglais (QWERTY américain) | Английский (QWERTY, США) |
| osk_prefs.rs:152 | Russian (ЙЦУКЕН) | 俄语（ЙЦУКЕН） | Ruso (ЙЦУКЕН) | Russe (ЙЦУКЕН) | Русский (ЙЦУКЕН) |
| perf_hud_layout.rs:84 | Off | 关闭 | Desactivado | Désactivé | Выкл. |
| perf_hud_layout.rs:85 | Level 1 · FPS Only | 1 级 · 仅帧率 | Nivel 1 · Solo FPS | Niveau 1 · FPS seuls | Уровень 1 · Только FPS |
| perf_hud_layout.rs:86 | Level 2 · Top Bar | 2 级 · 顶部栏 | Nivel 2 · Barra superior | Niveau 2 · Barre supérieure | Уровень 2 · Верхняя панель |
| perf_hud_layout.rs:87 | Level 3 · Detailed | 3 级 · 详细 | Nivel 3 · Detallado | Niveau 3 · Détaillé | Уровень 3 · Подробно |
| perf_hud_layout.rs:88 | Level 4 · Full | 4 级 · 完整 | Nivel 4 · Completo | Niveau 4 · Complet | Уровень 4 · Полностью |
| perf_hud_layout.rs:556 | Native FPS | 原生帧率 | FPS nativos | FPS natifs | Исходный FPS |
| perf_hud_layout.rs:557 | FrameGen Out | 插帧输出 | Salida de generación de fotogramas | Sortie des images générées | Вывод с генерацией кадров |
| perf_hud_layout.rs:558 | FT | 帧时 | Tiempo de fotograma | Temps d’image | Время кадра |
| perf_hud_layout.rs:559 | FT Range | 帧时范围 | Rango de tiempos de fotograma | Plage des temps d’image | Диапазон времени кадра |
| perf_hud_layout.rs:564 | BAT | 电池 | Bat. | Batt. | Бат. |
| perf_hud_layout.rs:565 | Scanout | 扫描输出 | Salida de imagen | Sortie d’affichage | Развёртка |

## 5. es/fr/ru 明显的整块残英：逐键替换（106 键、318 个值）

这 106 个相邻来源键在三包中的**当前值均与英文 key 完全相同**。原因同为未本地化的控件、功能名或提示；表中列出每个文件各自的准确行（列顺序 es/fr/ru），不是假设文件行号相同。建议值逐项对照占位符，保留软件名和环境变量；不对 Steam 品牌、单位、无语言内容的模板做硬改。这里的 106 个 key 与“源码缺键 2 个”是不同类别，不能相加称作翻译表缺项。

| 位置：es.toml / fr.toml / ru.toml | 英文 key (=三包当前值) | es 推荐 | fr 推荐 | ru 推荐 |
| --- | --- | --- | --- | --- |
| 3861 / 3861 / 3970 | Already on this drive | Ya está en esta unidad | Déjà sur ce disque | Уже на этом диске |
| 3862 / 3862 / 3971 | This game is already on this drive. | Este juego ya está en esta unidad. | Ce jeu se trouve déjà sur ce disque. | Игра уже находится на этом диске. |
| 3863 / 3863 / 3972 | Not enough space: need {need}, {free} free | Espacio insuficiente: se necesitan {need}; hay {free} disponibles. | Espace insuffisant : {need} nécessaires, {free} libres. | Недостаточно места: требуется {need}, свободно {free}. |
| 3864 / 3864 / 3973 | Temporary network error. You can retry shortly. | Error temporal de red. Inténtalo de nuevo en breve. | Erreur réseau temporaire. Réessayez dans un instant. | Временная ошибка сети. Вскоре можно будет повторить попытку. |
| 3865 / 3865 / 3974 | Storage was temporarily busy. You can retry shortly. | El almacenamiento estaba ocupado. Inténtalo de nuevo en breve. | Le stockage était occupé. Réessayez dans un instant. | Хранилище было занято. Вскоре можно будет повторить попытку. |
| 3866 / 3866 / 3975 | Retry available in {s} s | Puedes reintentar en {s} s | Nouvel essai possible dans {s} s | Повторить можно через {s} с |
| 3867 / 3867 / 3976 | Steam Input is off for this game. Direct controller input is used instead of saved layouts. | Steam Input está desactivado para este juego. Se usa la entrada directa del mando en lugar de las asignaciones guardadas. | Steam Input est désactivé pour ce jeu. L’entrée directe de la manette remplace les configurations enregistrées. | Steam Input отключён для этой игры. Вместо сохранённых раскладок используется прямой ввод геймпада. |
| 3868 / 3868 / 3977 | Steam Input is enabled for this game, but all controller types are off in Controller settings. | Steam Input está activo para este juego, pero todos los tipos de mando están desactivados en los ajustes del mando. | Steam Input est activé pour ce jeu, mais tous les types de manettes sont désactivés dans les paramètres des manettes. | Steam Input включён для этой игры, но все типы контроллеров отключены в настройках. |
| 3869 / 3869 / 3978 | All controller types are off in Controller settings. Saved layouts are inactive. | Todos los tipos de mando están desactivados en los ajustes. Las asignaciones guardadas están inactivas. | Tous les types de manettes sont désactivés dans les paramètres. Les configurations enregistrées sont inactives. | В настройках отключены все типы контроллеров. Сохранённые раскладки неактивны. |
| 3870 / 3870 / 3979 | The saved layout is unavailable. Choose Automatic (default) or another layout to replace it. | La asignación guardada no está disponible. Sustitúyela por Automático (predeterminado) u otra asignación. | La configuration enregistrée est indisponible. Remplacez-la par Automatique (par défaut) ou une autre configuration. | Сохранённая раскладка недоступна. Выберите «Автоматически (по умолчанию)» или другую раскладку. |
| 3871 / 3871 / 3980 | Gyro | Giroscopio | Gyroscope | Гироскоп |
| 3872 / 3872 / 3981 | Rumble | Vibración | Vibrations | Вибрация |
| 3873 / 3873 / 3982 | Standard input | Entrada estándar | Entrée standard | Стандартный ввод |
| 3874 / 3874 / 3983 | Motion sensor reported | Se ha detectado un sensor de movimiento | Capteur de mouvement détecté | Обнаружен датчик движения |
| 3875 / 3875 / 3984 | No gyro (Xbox 360 profile) | Sin giroscopio (perfil de Xbox 360) | Pas de gyroscope (profil Xbox 360) | Без гироскопа (профиль Xbox 360) |
| 3876 / 3876 / 3985 | Delete screenshot | Eliminar captura | Supprimer la capture d’écran | Удалить скриншот |
| 3877 / 3877 / 3986 | Delete this screenshot? | ¿Eliminar esta captura? | Supprimer cette capture d’écran ? | Удалить этот скриншот? |
| 3878 / 3878 / 3987 | This permanently deletes the screenshot file from this device. | Se eliminará permanentemente el archivo de captura de este dispositivo. | Le fichier de cette capture sera définitivement supprimé de cet appareil. | Файл скриншота будет безвозвратно удалён с этого устройства. |
| 3879 / 3879 / 3988 | Confirm delete | Confirmar eliminación | Confirmer la suppression | Подтвердить удаление |
| 3880 / 3880 / 3989 | Screenshot deleted | Captura eliminada | Capture supprimée | Скриншот удалён |
| 3881 / 3881 / 3990 | Couldn't delete screenshot | No se pudo eliminar la captura | Impossible de supprimer la capture | Не удалось удалить скриншот |
| 3882 / 3882 / 3991 | Share screenshot path | Compartir la ruta de la captura | Partager le chemin de la capture | Поделиться путём к скриншоту |
| 3883 / 3883 / 3992 | Copy this screenshot path to the clipboard? | ¿Copiar la ruta de esta captura al portapapeles? | Copier le chemin de cette capture dans le presse-papiers ? | Скопировать путь к этому скриншоту в буфер обмена? |
| 3884 / 3884 / 3993 | Screenshot path copied | Ruta de la captura copiada | Chemin de la capture copié | Путь к скриншоту скопирован |
| 3885 / 3885 / 3994 | This screenshot file is missing or unreadable. | El archivo de la captura no existe o no se puede leer. | Le fichier de la capture est introuvable ou illisible. | Файл скриншота отсутствует или не читается. |
| 3886 / 3886 / 3995 | Sign in to view Workshop activity. | Inicia sesión para ver la actividad de Workshop. | Connectez-vous pour voir l’activité du Workshop. | Войдите, чтобы посмотреть активность Мастерской. |
| 3887 / 3887 / 3996 | Subscribe failed | No se pudo completar la suscripción | Échec de l’abonnement | Не удалось подписаться |
| 3888 / 3888 / 3997 | Unsubscribe failed | No se pudo cancelar la suscripción | Échec du désabonnement | Не удалось отписаться |
| 3889 / 3889 / 3998 | Last subscribe request failed. Subscription state was not changed. | La última solicitud de suscripción falló. La suscripción no ha cambiado. | La dernière demande d’abonnement a échoué. L’état de l’abonnement n’a pas changé. | Последний запрос на подписку не выполнен. Состояние подписки не изменилось. |
| 3890 / 3890 / 3999 | Last unsubscribe request failed. Subscription state was not changed. | La última cancelación falló. La suscripción no ha cambiado. | La dernière demande de désabonnement a échoué. L’état de l’abonnement n’a pas changé. | Последний запрос на отмену подписки не выполнен. Состояние подписки не изменилось. |
| 3891 / 3891 / 4000 | Offline. Showing cached Workshop records only. | Sin conexión. Solo se muestran registros de Workshop en caché. | Hors ligne. Seules les données du Workshop en cache sont affichées. | Нет сети. Показаны только сохранённые данные Мастерской. |
| 3892 / 3892 / 4001 | Reconnecting. Workshop updates will resume when online. | Reconectando. Workshop volverá a actualizarse cuando haya conexión. | Reconnexion en cours. Les mises à jour du Workshop reprendront une fois en ligne. | Идёт переподключение. Обновления Мастерской возобновятся после подключения. |
| 3893 / 3893 / 4002 | Offline. Showing cached news only. | Sin conexión. Solo se muestran noticias en caché. | Hors ligne. Seules les actualités en cache sont affichées. | Нет сети. Показаны только сохранённые новости. |
| 3894 / 3894 / 4003 | Account security and contact changes open on Steam's website and aren't completed locally. | Los cambios de seguridad y contacto se realizan en el sitio de Steam, no en este dispositivo. | Les modifications de sécurité et de coordonnées se font sur le site de Steam, pas sur cet appareil. | Параметры безопасности и контактные данные меняются на сайте Steam, а не на этом устройстве. |
| 3895 / 3895 / 4004 | Connect to Steam to view this page. | Conéctate a Steam para ver esta página. | Connectez-vous à Steam pour afficher cette page. | Подключитесь к Steam, чтобы открыть страницу. |
| 3896 / 3896 / 4005 | Parental controls and purchase requests | Control parental y solicitudes de compra | Contrôle parental et demandes d’achat | Родительский контроль и запросы на покупку |
| 3897 / 3897 / 4006 | Detailed | Detallado | Détaillé | Подробно |
| 3898 / 3898 / 4007 | Linear | Lineal | Linéaire | Линейная |
| 3899 / 3899 / 4008 | Nearest | Vecino más próximo | Au plus proche voisin | Ближайший сосед |
| 3901 / 3901 / 4010 | Performance profile | Perfil de rendimiento | Profil de performances | Профиль производительности |
| 3902 / 3902 / 4011 | Active profile | Perfil activo | Profil actif | Активный профиль |
| 3903 / 3903 / 4012 | Global profile | Perfil global | Profil global | Глобальный профиль |
| 3904 / 3904 / 4013 | Per-game · App {id} | Por juego · Aplicación {id} | Par jeu · Application {id} | Для игры · Приложение {id} |
| 3905 / 3905 / 4014 | Per-game · {name} (#{id}) | Por juego · {name} (#{id}) | Par jeu · {name} (nº {id}) | Для игры · {name} (№ {id}) |
| 3906 / 3906 / 4015 | Use per-game profile | Usar un perfil por juego | Utiliser un profil par jeu | Использовать профиль для игры |
| 3907 / 3907 / 4016 | Launch a game to enable a per-game profile. Changes here apply to the global profile. | Inicia un juego para activar su perfil. Los cambios de esta pantalla se aplican al perfil global. | Lancez un jeu pour activer son profil. Les changements effectués ici s’appliquent au profil global. | Запустите игру, чтобы включить её профиль. Эти изменения применяются к глобальному профилю. |
| 3908 / 3908 / 4017 | FPS limit | Límite de FPS | Limite d’images/s | Ограничение FPS |
| 3909 / 3909 / 4018 | Refresh rate | Frecuencia de actualización | Fréquence de rafraîchissement | Частота обновления |
| 3910 / 3910 / 4019 | Allow tearing | Permitir desgarro de imagen | Autoriser le déchirement d’image | Разрешить разрывы изображения |
| 3911 / 3911 / 4020 | Performance overlay | Superposición de rendimiento | Overlay de performances | Оверлей производительности |
| 3912 / 3912 / 4021 | Scaling filter | Filtro de escalado | Filtre de mise à l’échelle | Фильтр масштабирования |
| 3913 / 3913 / 4022 | Reset profile | Restablecer perfil | Réinitialiser le profil | Сбросить профиль |
| 3914 / 3914 / 4023 | Could not save performance profile. Changes remain active for this session. | No se pudo guardar el perfil. Los cambios siguen activos en esta sesión. | Impossible d’enregistrer le profil de performances. Les changements restent actifs pour cette session. | Не удалось сохранить профиль производительности. Изменения действуют до конца сеанса. |
| 3915 / 3915 / 4024 | Saved performance profiles could not be read. Defaults were restored. | No se pudieron leer los perfiles guardados. Se restauraron los valores predeterminados. | Lecture des profils enregistrés impossible. Les valeurs par défaut ont été rétablies. | Не удалось прочитать сохранённые профили. Восстановлены настройки по умолчанию. |
| 3916 / 3916 / 4025 | Applies on next game launch ({n} runtime overrides). Auto-HDR and NPU power settings stay untouched. | Se aplicará al iniciar el juego ({n} ajustes de ejecución). Auto-HDR y la gestión de energía de la NPU no cambian. | Application au prochain lancement du jeu ({n} réglages d’exécution). L’Auto-HDR et l’alimentation du NPU restent inchangés. | Вступит в силу при следующем запуске игры (переопределений: {n}). Auto-HDR и питание NPU не изменятся. |
| 3917 / 3917 / 4026 | Default profile active. Auto-HDR, frame generation, and NPU power settings stay untouched. | Perfil predeterminado activo. Auto-HDR, la generación de fotogramas y la energía de la NPU no cambian. | Profil par défaut actif. L’Auto-HDR, la génération d’images et l’alimentation du NPU restent inchangés. | Активен профиль по умолчанию. Auto-HDR, генерация кадров и питание NPU не изменены. |
| 3918 / 3918 / 4027 | Remember me | Recordarme | Se souvenir de moi | Запомнить меня |
| 3919 / 3919 / 4028 | Direct scanout | Salida directa | Affichage direct | Прямой вывод |
| 3920 / 3920 / 4029 | Hardware direct scanout | Salida directa por hardware | Affichage direct matériel | Аппаратный прямой вывод |
| 3921 / 3921 / 4030 | GPU composite | Composición por GPU | Composition par le GPU | Компоновка на GPU |
| 3922 / 3922 / 4031 | Virtual output | Salida virtual | Sortie virtuelle | Виртуальный выход |
| 3923 / 3923 / 4032 | Proton Wayland driver (PROTON_ENABLE_WAYLAND) | Controlador Wayland de Proton (PROTON_ENABLE_WAYLAND) | Pilote Wayland de Proton (PROTON_ENABLE_WAYLAND) | Драйвер Wayland для Proton (PROTON_ENABLE_WAYLAND) |
| 3924 / 3924 / 4033 | On (Wayland) | Activado (Wayland) | Activé (Wayland) | Вкл. (Wayland) |
| 3925 / 3925 / 4034 | On (Xwayland fallback) | Activado (alternativa Xwayland) | Activé (repli sur Xwayland) | Вкл. (резервный Xwayland) |
| 3926 / 3926 / 4035 | Off (Xwayland) | Desactivado (Xwayland) | Désactivé (Xwayland) | Выкл. (Xwayland) |
| 3927 / 3927 / 4036 | Proton games only | Solo juegos con Proton | Jeux Proton uniquement | Только для игр Proton |
| 3928 / 3928 / 4037 | The selected Proton version may not support native Wayland; Xwayland remains available. | La versión de Proton seleccionada podría no admitir Wayland nativo; Xwayland sigue disponible. | La version de Proton choisie peut ne pas gérer Wayland en natif ; Xwayland reste disponible. | Выбранная версия Proton может не поддерживать Wayland напрямую. Xwayland останется доступным. |
| 3929 / 3929 / 4038 | Opt-in per game (default Off). Enables PROTON_ENABLE_WAYLAND=1 for compatible Proton builds such as Proton 11 ARM64 while preserving Auto-HDR, game language, and Xwayland fallback. | Se activa por juego (desactivado por defecto). Habilita PROTON_ENABLE_WAYLAND=1 en versiones compatibles como Proton 11 ARM64, sin cambiar Auto-HDR, el idioma del juego ni la alternativa Xwayland. | Activation par jeu (désactivée par défaut). Active PROTON_ENABLE_WAYLAND=1 pour les versions compatibles, dont Proton 11 ARM64, sans modifier l’Auto-HDR, la langue du jeu ni le repli sur Xwayland. | Включается для каждой игры отдельно (по умолчанию выключено). Задаёт PROTON_ENABLE_WAYLAND=1 для совместимых сборок, например Proton 11 ARM64. Auto-HDR, язык игры и резервный Xwayland сохраняются. |
| 3930 / 3930 / 4039 | Read-only | Solo lectura | Lecture seule | Только чтение |
| 3931 / 3931 / 4040 | Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled. | La gestión de energía de la NPU de Odin3 es de solo lectura. Los controles de escritura y ciclo de vida están desactivados. | L’alimentation du NPU de l’Odin3 est en lecture seule. L’écriture et les commandes de cycle de vie sont désactivées. | Питание NPU в Odin3 доступно только для чтения. Запись и управление жизненным циклом отключены. |
| 3932 / 3932 / 4041 | Staged package state could not be verified. Upgrade and rollback are unavailable. | No se pudo verificar el estado del paquete preparado. No es posible actualizar ni revertir. | L’état du paquet préparé n’a pas pu être vérifié. La mise à niveau et la restauration sont indisponibles. | Не удалось проверить состояние подготовленного пакета. Обновление и откат недоступны. |
| 3933 / 3933 / 4042 | Verified package #{hash} | Paquete verificado #{hash} | Paquet vérifié nº {hash} | Проверенный пакет № {hash} |
| 3934 / 3934 / 4043 | Rollback backup available: {version} | Copia de seguridad disponible para revertir a {version} | Sauvegarde de restauration disponible : {version} | Есть резервная копия для отката: {version} |
| 3935 / 3935 / 4044 | No rollback backup saved yet. | Aún no hay una copia de seguridad para revertir. | Aucune sauvegarde de restauration pour le moment. | Резервной копии для отката пока нет. |
| 3936 / 3936 / 4045 | Roll back plugin | Revertir complemento | Restaurer le plugin | Откатить плагин |
| 3937 / 3937 / 4046 | Upgrade plugin | Actualizar complemento | Mettre le plugin à niveau | Обновить плагин |
| 3938 / 3938 / 4047 | Install plugin | Instalar complemento | Installer le plugin | Установить плагин |
| 3939 / 3939 / 4048 | Confirm install | Confirmar instalación | Confirmer l’installation | Подтвердить установку |
| 3940 / 3940 / 4049 | Confirm upgrade | Confirmar actualización | Confirmer la mise à niveau | Подтвердить обновление |
| 3941 / 3941 / 4050 | Confirm rollback | Confirmar reversión | Confirmer la restauration | Подтвердить откат |
| 3943 / 3943 / 4052 | This version newly requests root access. | Esta versión solicita acceso root por primera vez. | Cette version demande désormais les droits root. | Эта версия впервые запрашивает права root. |
| 3944 / 3944 / 4053 | The current version will be backed up for rollback. | Se hará una copia de la versión actual para poder revertir. | La version actuelle sera sauvegardée pour permettre la restauration. | Текущая версия будет сохранена для отката. |
| 3945 / 3945 / 4054 | Saved permissions for this plugin will be cleared. | Se borrarán los permisos guardados de este complemento. | Les autorisations enregistrées de ce plugin seront effacées. | Сохранённые разрешения этого плагина будут удалены. |
| 3946 / 3946 / 4055 | Only this plugin is modified. Other plugins are untouched. | Solo se modifica este complemento. Los demás no cambian. | Seul ce plugin est modifié. Les autres restent inchangés. | Меняется только этот плагин. Остальные не затрагиваются. |
| 3947 / 3947 / 4056 | Verifying staged plugin package… | Verificando el paquete del complemento preparado… | Vérification du paquet de plugin préparé… | Проверка подготовленного пакета плагина… |
| 3948 / 3948 / 4057 | Applying staged package change… | Aplicando el cambio al paquete preparado… | Application de la modification du paquet préparé… | Применение изменений подготовленного пакета… |
| 3949 / 3949 / 4058 | Plugin installed. Refresh to verify Loader state. | Complemento instalado. Actualiza para comprobar el estado de Loader. | Plugin installé. Actualisez pour vérifier l’état du Loader. | Плагин установлен. Обновите сведения, чтобы проверить состояние Loader. |
| 3950 / 3950 / 4059 | Plugin upgraded. Previous version backed up for rollback. | Complemento actualizado. Se guardó la versión anterior para poder revertir. | Plugin mis à niveau. La version précédente a été sauvegardée en vue d’une restauration. | Плагин обновлён. Для отката сохранена предыдущая версия. |
| 3951 / 3951 / 4060 | Plugin rolled back to the verified backup. | Se restauró el complemento desde la copia verificada. | Le plugin a été restauré depuis la sauvegarde vérifiée. | Плагин восстановлен из проверенной резервной копии. |
| 3952 / 3952 / 4061 | Plugin package updated, but some saved permissions still need cleanup. Refresh Saved permissions. | Paquete actualizado. Quedan permisos guardados por borrar. Actualiza la lista de permisos guardados. | Paquet mis à jour. Certaines autorisations enregistrées restent à nettoyer. Actualisez leur liste. | Пакет обновлён. Не все сохранённые разрешения очищены. Обновите список разрешений. |
| 3953 / 3953 / 4062 | No verified rollback backup is available for this plugin. | No hay una copia verificada para revertir este complemento. | Aucune sauvegarde vérifiée n’est disponible pour restaurer ce plugin. | Для этого плагина нет проверенной резервной копии. |
| 3954 / 3954 / 4063 | The rollback backup is missing or could not be verified. Other plugins were not changed. | La copia de seguridad no existe o no pudo verificarse. Los demás complementos no han cambiado. | La sauvegarde est absente ou invérifiable. Les autres plugins n’ont pas été modifiés. | Резервная копия отсутствует или не прошла проверку. Остальные плагины не изменены. |
| 3955 / 3955 / 4064 | Package digest verification failed. No plugins were changed. | Falló la verificación del resumen del paquete. No se modificó ningún complemento. | Échec de la vérification de l’empreinte du paquet. Aucun plugin n’a été modifié. | Контрольная сумма пакета не прошла проверку. Плагины не изменены. |
| 3956 / 3956 / 4065 | The plugin changed before confirmation completed. Refresh and try again. | El complemento cambió antes de la confirmación. Actualiza e inténtalo de nuevo. | Le plugin a changé avant la confirmation. Actualisez, puis réessayez. | Плагин изменился до завершения подтверждения. Обновите сведения и повторите. |
| 3957 / 3957 / 4066 | The staged package is invalid or unsafe. No plugins were changed. | El paquete preparado no es válido o no es seguro. No se modificó ningún complemento. | Le paquet préparé est invalide ou dangereux. Aucun plugin n’a été modifié. | Подготовленный пакет некорректен или небезопасен. Плагины не изменены. |
| 3958 / 3958 / 4067 | The staged package matches the installed version. No changes were made. | El paquete coincide con la versión instalada. No se realizaron cambios. | Le paquet correspond à la version installée. Aucune modification n’a été effectuée. | Пакет совпадает с установленной версией. Изменений нет. |
| 3959 / 3959 / 4068 | The staged package change could not be completed. Other plugins were not changed. | No se pudo completar el cambio del paquete. Los demás complementos no se modificaron. | Impossible de terminer la modification du paquet. Les autres plugins n’ont pas été modifiés. | Не удалось применить изменения пакета. Остальные плагины не изменены. |
| 3960 / 3960 / 4069 | Off · Direct scanout preserved | Desactivado · Se mantiene la salida directa | Désactivé · Affichage direct préservé | Выкл. · Прямой вывод сохранён |
| 3961 / 3961 / 4070 | LSFG-VK ready (off) · Direct scanout preserved | LSFG-VK listo (desactivado) · Salida directa preservada | LSFG-VK prêt (désactivé) · Affichage direct préservé | LSFG-VK готов (выкл.) · Прямой вывод сохранён |
| 3962 / 3962 / 4071 | LSFG-VK active ({multiplier}x · {mode}) | LSFG-VK activo ({multiplier}× · {mode}) | LSFG-VK actif ({multiplier}× · {mode}) | LSFG-VK активен ({multiplier}× · {mode}) |
| 3963 / 3963 / 4072 | LSFG-VK active ({multiplier}x) | LSFG-VK activo ({multiplier}×) | LSFG-VK actif ({multiplier}×) | LSFG-VK активен ({multiplier}×) |
| 3964 / 3964 / 4073 | LSFG-VK unavailable · Direct scanout preserved | LSFG-VK no disponible · Se mantiene la salida directa | LSFG-VK indisponible · Affichage direct préservé | LSFG-VK недоступен · Прямой вывод сохранён |
| 3965 / 3965 / 4074 | Frame generation is off. Hardware direct scanout stays active with zero Vulkan layer overhead. | La generación de fotogramas está desactivada. La salida directa por hardware sigue activa sin sobrecarga de la capa Vulkan. | La génération d’images est désactivée. L’affichage direct matériel reste actif sans surcoût de couche Vulkan. | Генерация кадров отключена. Аппаратный прямой вывод работает без накладных расходов слоя Vulkan. |
| 3966 / 3966 / 4075 | LSFG-VK is installed but inactive. Direct scanout remains preserved unless enabled per game. | LSFG-VK está instalado pero inactivo. La salida directa se mantiene salvo que lo actives para el juego. | LSFG-VK est installé mais inactif. L’affichage direct est préservé sauf activation pour le jeu. | LSFG-VK установлен, но неактивен. Прямой вывод сохраняется, пока функция не включена для игры. |
| 3967 / 3967 / 4076 | Vulkan frame-generation layer is active ({multiplier}x). Turn off ENABLE_LSFG_VK to restore hardware direct scanout. | La capa Vulkan de generación de fotogramas está activa ({multiplier}×). Desactiva ENABLE_LSFG_VK para restaurar la salida directa por hardware. | La couche Vulkan de génération d’images est active ({multiplier}×). Désactivez ENABLE_LSFG_VK pour rétablir l’affichage direct matériel. | Слой генерации кадров Vulkan активен ({multiplier}×). Отключите ENABLE_LSFG_VK, чтобы восстановить аппаратный прямой вывод. |
| 3968 / 3968 / 4077 | ENABLE_LSFG_VK is set, but the LSFG-VK Vulkan layer manifest was not found. Direct scanout remains preserved. | ENABLE_LSFG_VK está activo, pero no se encontró el manifiesto de la capa Vulkan de LSFG-VK. Se mantiene la salida directa. | ENABLE_LSFG_VK est défini, mais le manifeste de la couche Vulkan LSFG-VK est introuvable. L’affichage direct est préservé. | ENABLE_LSFG_VK задан, но манифест слоя Vulkan для LSFG-VK не найден. Прямой вывод сохранён. |

## 6. 硬件信息与动态格式：不能只搜相邻英汉字符串

system/hardware_info.rs:72–76 将俄、法、西语明确映射到 En。下列 24 种标签按显示意义迁移（同一值关联多处时合并）；CPU/GPU/FEX-Emu 这类品牌/缩写不计。箭头表示推荐与现有通用词区分的英文 key，避免把预览动作翻成系统更新通道等错误。

| 源码位置 | 当前字符串／建议英文 key | zh-CN | es | fr | ru |
| --- | --- | --- | --- | --- | --- |
| system/hardware_info.rs:114 | Stable | 稳定版 | Estable | Stable | Стабильная |
| system/hardware_info.rs:115 | Beta | 测试版 | Beta | Bêta | Бета |
| system/hardware_info.rs:116 | Preview → Preview channel | 预览版 | Canal de vista previa | Canal de préversion | Предварительная версия |
| system/hardware_info.rs:175; system/hardware_info.rs:258; system/hardware_info.rs:779 | Unknown | 未知 | Desconocido | Inconnu | Неизвестно |
| system/hardware_info.rs:196 | OS Version | 系统版本 | Versión del sistema | Version du système | Версия ОС |
| system/hardware_info.rs:197 | Kernel | 内核 | Núcleo | Noyau | Ядро |
| system/hardware_info.rs:198 | Compositor | 合成器 | Compositor | Compositeur | Композитор |
| system/hardware_info.rs:199 | Mesa Driver | Mesa 驱动 | Controlador Mesa | Pilote Mesa | Драйвер Mesa |
| system/hardware_info.rs:201 | Default Proton | 默认 Proton | Proton predeterminado | Proton par défaut | Proton по умолчанию |
| system/hardware_info.rs:202 | Aurora Build | Aurora 构建版本 | Compilación de Aurora | Version d’Aurora | Сборка Aurora |
| system/hardware_info.rs:203 | Update Channel | 更新通道 | Canal de actualizaciones | Canal de mise à jour | Канал обновлений |
| system/hardware_info.rs:251 | Charging | 充电中 | Cargando | En charge | Заряжается |
| system/hardware_info.rs:253 | Discharging | 放电中 | Descargando | En décharge | Разряжается |
| system/hardware_info.rs:255 | Full → Battery full | 已充满 | Carga completa | Batterie pleine | Полностью заряжена |
| system/hardware_info.rs:257 | Not Charging | 未充电 | No se está cargando | Pas en charge | Не заряжается |
| system/hardware_info.rs:517 | Internal Storage | 内置存储 | Almacenamiento interno | Stockage interne | Внутренний накопитель |
| system/hardware_info.rs:518 | microSD Card | microSD 卡 | Tarjeta microSD | Carte microSD | Карта microSD |
| system/hardware_info.rs:519 | External USB | 外接 USB 存储 | Unidad USB externa | Stockage USB externe | Внешний USB-накопитель |
| system/hardware_info.rs:541 | Healthy → Drive healthy | 状态良好 | Unidad en buen estado | Disque en bon état | Диск исправен |
| system/hardware_info.rs:542 | High Usage | 空间紧张 | Uso elevado | Utilisation élevée | Большой объём занят |
| system/hardware_info.rs:543 | Low Space | 空间不足 | Poco espacio | Espace insuffisant | Мало места |
| system/hardware_info.rs:544 | Unavailable | 不可用 | No disponible | Indisponible | Недоступно |
| system/hardware_info.rs:772 | Active | 运行中 | Activo | Actif | Активно |
| system/hardware_info.rs:773 | Inactive | 未运行 | Inactivo | Inactif | Неактивно |

### 格式化文案：保留动态值，不翻译设备名、插件名或 SSID

下面的 key 使用**具名占位符**，不是对 Rust 源字符串原样全局搜索替换。旧的匿名 {}、计数顺序与浮点格式请在相邻源行核实；正负号、小数位和补零先按旧逻辑格式化后作为 x/y/z、pct、mins 等参数传入。日期优先使用面向当前语言的格式化器：中文传月份数字；西法传月份名称；俄语应使用日期所需属格，不能继续传英文月份。安全提示不删“只读／原设置未变”。

| 源码位置 | 建议英文 key | zh-CN | es | fr | ru |
| --- | --- | --- | --- | --- | --- |
| quick_access/decky/management.rs:2107 | Quarantined ({crashes} crashes in window): plugin loading paused to protect UI. | 已隔离：近期崩溃 {crashes} 次。为保护界面，已暂停加载插件。 | En cuarentena tras {crashes} fallos recientes. Se pausa la carga del complemento para proteger la interfaz. | Mis en quarantaine après {crashes} plantages récents. Le chargement du plugin est suspendu pour protéger l’interface. | Карантин после недавних сбоев: {crashes}. Загрузка плагина приостановлена для защиты интерфейса. |
| quick_access/decky/management.rs:2138 | Recent health faults: {crashes} crashes · {timeouts} RPC timeouts | 近期异常：崩溃 {crashes} 次，RPC 超时 {timeouts} 次 | Fallos recientes: {crashes} cierres · {timeouts} tiempos de espera RPC agotados | Incidents récents : {crashes} plantages · {timeouts} expirations RPC | Недавние сбои: аварийных завершений — {crashes}, тайм-аутов RPC — {timeouts} |
| quick_access/decky/management.rs:2160 | Quarantined crash-loop plugins: {count} | 因反复崩溃被隔离的插件：{count} | Complementos en cuarentena por fallos repetidos: {count} | Plugins mis en quarantaine pour plantages répétés : {count} | Плагинов в карантине из-за повторных сбоев: {count} |
| quick_access/decky/management.rs:2167 | Reset quarantine: {plugin_name} | 解除隔离：{plugin_name} | Quitar la cuarentena: {plugin_name} | Lever la quarantaine : {plugin_name} | Снять карантин: {plugin_name} |
| quick_access/decky/local_bridge/wine_cellar.rs:380 | Compatibility tool '{safe_tool}' is missing or was removed. Switch to '{fallback}' or reinstall it in Wine Cellar. Original Steam settings were not changed. | 缺少兼容工具“{safe_tool}”。请改用“{fallback}”或在 Wine Cellar 中重装。Steam 原有设置未变。 | Falta la herramienta «{safe_tool}». Usa «{fallback}» o reinstálala en Wine Cellar. No se han cambiado los ajustes originales de Steam. | L’outil « {safe_tool} » est introuvable. Utilisez « {fallback} » ou réinstallez-le dans Wine Cellar. Les réglages Steam d’origine restent inchangés. | Инструмент «{safe_tool}» отсутствует. Выберите «{fallback}» или переустановите его в Wine Cellar. Исходные настройки Steam не изменены. |
| quick_access/decky/local_bridge/wine_cellar.rs:383 | Compatibility tool '{safe_tool}' is missing or was removed and no fallback tool is installed. Install a Proton/Wine tool in Wine Cellar. Original Steam settings were not changed. | 缺少兼容工具“{safe_tool}”，也没有备用工具。请在 Wine Cellar 安装 Proton/Wine 工具。Steam 原有设置未变。 | Falta «{safe_tool}» y no hay una alternativa instalada. Instala una herramienta Proton/Wine en Wine Cellar. No se han cambiado los ajustes originales de Steam. | L’outil « {safe_tool} » est absent et aucun outil de secours n’est installé. Installez un outil Proton/Wine dans Wine Cellar. Les réglages Steam d’origine restent inchangés. | Инструмент «{safe_tool}» отсутствует, запасной не установлен. Установите инструмент Proton/Wine в Wine Cellar. Исходные настройки Steam не изменены. |
| quick_access/framegen_status.rs:404 | LSFG-VK active ({multiplier}x · Virtual output) | LSFG-VK 已启用（{multiplier} 倍 · 虚拟输出） | LSFG-VK activo ({multiplier}× · salida virtual) | LSFG-VK actif ({multiplier}× · sortie virtuelle) | LSFG-VK активен ({multiplier}× · виртуальный выход) |
| screens/chat_history.rs:180 | {month} {day} | {month}月{day}日 | {day} de {month} | {day} {month} | {day} {month} |
| screens/chat_history.rs:186 | {month} {day}, {year} | {year}年{month}月{day}日 | {day} de {month} de {year} | {day} {month} {year} | {day} {month} {year} г. |
| screens/controller_layout.rs:240 | On · {count} slots | 已启用 · {count} 个槽位 | Activado · {count} espacios | Activé · {count} emplacements | Вкл. · Ячеек: {count} |
| screens/controller_layout.rs:742 | Default action set · {binding_count} bindings · Active layers: {layer_list} · Overrides: {overrides} | 默认动作集 · 绑定：{binding_count} · 当前动作层：{layer_list} · 覆盖：{overrides} | Conjunto predeterminado · Asignaciones: {binding_count} · Capas activas: {layer_list} · Excepciones: {overrides} | Ensemble par défaut · Affectations : {binding_count} · Couches actives : {layer_list} · Surcharges : {overrides} | Набор по умолчанию · Назначения: {binding_count} · Активные слои: {layer_list} · Переопределения: {overrides} |
| settings/pad_test.rs:233 | Warning: {device} ({profile}) virtual target lacks native gyro. Switch to Steam Deck (deck-uhid) or DualSense (ds5) to calibrate. | 虚拟控制器 {device}（{profile}）不支持原生陀螺仪。请切换到 Steam Deck（deck-uhid）或 DualSense（ds5）再校准。 | El mando virtual {device} ({profile}) no admite giroscopio nativo. Cambia a Steam Deck (deck-uhid) o a DualSense (ds5) para calibrarlo. | La manette virtuelle {device} ({profile}) ne gère pas le gyroscope natif. Passez à Steam Deck (deck-uhid) ou à DualSense (ds5) pour l’étalonner. | Виртуальный контроллер {device} ({profile}) не поддерживает встроенный гироскоп. Для калибровки переключитесь на Steam Deck (deck-uhid) или DualSense (ds5). |
| settings/pad_test.rs:298 | Calibrating {collected}/{target} | 正在校准：{collected}/{target} | Calibrando: {collected}/{target} | Étalonnage : {collected}/{target} | Калибровка: {collected}/{target} |
| settings/pad_test.rs:309 | Zero-drift calibrated ({x}, {y}, {z} deg/s) | 零偏已校准（{x}、{y}、{z} °/s） | Deriva en reposo calibrada ({x}, {y}, {z} °/s) | Dérive au repos étalonnée ({x}, {y}, {z} °/s) | Смещение в покое откалибровано ({x}, {y}, {z} °/с) |
| settings/pad_test/display.rs:456 | Bias ({x}, {y}, {z}) | 零偏（{x}、{y}、{z}） | Desviación ({x}, {y}, {z}) | Décalage ({x}, {y}, {z}) | Смещение ({x}, {y}, {z}) |
| steam_skin_controller.rs:979 | Gyro input is not supported on {target_device_label} | {target_device_label} 不支持陀螺仪输入 | {target_device_label} no admite entrada de giroscopio | {target_device_label} ne gère pas les entrées gyroscopiques | {target_device_label} не поддерживает ввод с гироскопа |
| system/controls.rs:700 | Connected to {ssid} | 已连接至 {ssid} | Conectado a {ssid} | Connecté à {ssid} | Подключено к {ssid} |
| system/hardware_info.rs:331 | Health {health}% | 健康度 {health}% | Salud: {health}% | Santé : {health} % | Состояние: {health}% |
| system/hardware_info.rs:340 | {cycles} cycles | 循环次数：{cycles} | Ciclos: {cycles} | Cycles : {cycles} | Циклов: {cycles} |
| system/hardware_info.rs:662 | {status} · {kind}{fs_part} · {pct}% used ({avail} free) | {status} · {kind}{fs_part} · 已用 {pct}%（可用 {avail}） | {status} · {kind}{fs_part} · {pct}% usado ({avail} disponibles) | {status} · {kind}{fs_part} · {pct} % utilisé ({avail} disponibles) | {status} · {kind}{fs_part} · Занято {pct}% (свободно {avail}) |
| system/hardware_info.rs:805 | Odin3 NPU Power ({state}, {preset}, Read-Only){temps_suffix} | Odin3 NPU 功耗（{state}，{preset}，只读）{temps_suffix} | Energía de la NPU de Odin3 ({state}, {preset}, solo lectura){temps_suffix} | Alimentation du NPU de l’Odin3 ({state}, {preset}, lecture seule){temps_suffix} | Питание NPU в Odin3 ({state}, {preset}, только чтение){temps_suffix} |
| perf_hud_layout.rs:482 | {mins} min | {mins} 分钟 | {mins} min | {mins} min | {mins} мин |
| perf_hud_layout.rs:484 | {hours} h {mins} min | {hours} 小时 {mins} 分钟 | {hours} h {mins} min | {hours} h {mins} min | {hours} ч {mins} мин |

## 7. 1080p 掌机的风险：先算控件的逻辑宽度，不是拿 1920 除以字数

- **Steam QAM**：steam_skin.rs:287–288 规定标称总宽 348、图标栏 48；steam_skin_panels.rs:17 的内容内边距为 16；quick_access.rs:879–882 会按实际面板和缩放调整。标称正文约 268 逻辑点。menu.rs:2269–2279 的 note 使用 17.5 点字号、扣 8 点余量、最多 4 行；每一行约容 **14–15 个全角字**。长于约 30 全角单位就可能进入第三行，超过约 59 单位才可能碰到第四行上限。实际字体、图标、遮挡、动态参数会改变结果。
- **单行按钮**：quick_access.rs:1926–1951 把标签和值传给 steam_skin_panels.rs:277–325；右值最多占行宽 42%，左侧有 16+28 点图标/留白，右侧 16 点，另留 8 点。若正文行约 300 点且右值占满，其左标签约 106 点，以 15 点字号仅够约 7 个全角字。右值为空时约 16 字；不要把所有 8 字标签都报成裁切。例 quick_access.rs:3351 的“读取内屏刷新率”共 7 字，加长右值时属于边缘值，可简为“查内屏刷新率”。
- **设置栏**：settings.rs:719–723 的 Steam 设置栏取 20% 宽度、最小 240×缩放，最终不超过总宽的 34%；默认皮肤另用 settings.rs:890–895 的 26%/32% 预算。settings.rs:931–954 按折行高度增加行高，**三行意味着占屏／挤走下一项，不等于文字已被截掉**。以下设置说明按 **约 16 个全角字/行的窄窗情形** 做压力筛选，不冒充 1920×1080 实机截图。仅当同一条设置的警告或限定在其他位置仍可读时，才可进一步隐藏详情。

**高优先复核：11 个不同键**。下表“现宽”采用汉字/全角标点 1、ASCII 0.5 的可复算字面估算；包含动态参数的以实际值另测。中文修订保留只读、回退、权限或硬件限制。窄窗高风险不是已复现缺陷。

| 显示源码位置 | 词表位置 | 英文 key | 当前中文 | 现宽（约，全角单位） | 建议中文 |
| --- | --- | --- | --- | --- | --- |
| quick_access/decky.rs:922 | zh-CN.toml:2725 | Decky Loader did not respond in time. | 等待 Decky Loader 响应超时，未自动重试；请确认服务正常后手动点击刷新。 | 35 | Decky Loader 响应超时，未自动重试。请检查服务后刷新。 |
| quick_access/decky.rs:915 | zh-CN.toml:2726 | Decky Loader is not running. Showing local installations. | Decky Loader 未运行，仅显示本机插件信息；请先启动 Decky Loader 后手动点击刷新。 | 39.5 | Decky Loader 未运行，仅显示本机插件。启动后请刷新。 |
| quick_access/decky.rs:914 | zh-CN.toml:2753 | Steam is running. Its Decky connection is reserved. | 官方 Steam 客户端正在运行，Aurora 不会抢占其 Decky 前端连接；退出官方 Steam 后请手动点击刷新。 | 47 | Steam 正在使用 Decky 连接。退出 Steam 后请刷新。 |
| quick_access/decky/host.rs:202; quick_access/decky/local_bridge/wine_cellar.rs:258 | zh-CN.toml:3688 | Local read-only connection authorized for this view. Only backend status and notifications are shown; installation, removal, updates, restarts and external links stay disabled. | 已允许本次打开期间的本机只读连接。仅显示后端状态和通知；安装、卸载、更新、重启和外部链接仍禁用。 | 48 | 仅本次允许本机只读连接，只显示后端状态和通知。安装、卸载、更新、重启和外链均禁用。 |
| quick_access/decky/host.rs:205 | zh-CN.toml:3689 | Local read-only connection authorized by a saved permission. Only backend status and notifications are shown; installation, removal, updates, restarts and external links stay disabled. | 已通过保存的权限允许本机只读连接。仅显示后端状态和通知；安装、卸载、更新、重启和外部链接仍禁用。 | 48 | 已按保存的许可建立本机只读连接，只显示后端状态和通知。安装、卸载、更新、重启和外链均禁用。 |
| quick_access/framegen_status.rs:476; quick_access/framegen_status.rs:638 | zh-CN.toml:3939 | ENABLE_LSFG_VK is set, but the LSFG-VK Vulkan layer manifest was not found. Direct scanout remains preserved. | 已设置 ENABLE_LSFG_VK，但未找到 LSFG-VK 的 Vulkan 隐式层清单文件。当前继续保持直接扫描输出。 | 46 | 已设置 ENABLE_LSFG_VK，但缺少 LSFG-VK 的 Vulkan 层清单。保留直出。 |
| settings/game_input.rs:333 | zh-CN.toml:4579 | Deck motion uses hidraw. A pure deck-uhid target may not appear as a standard SDL3 gamepad; xb360 provides buttons and sticks, not gyro. | Deck 体感使用 hidraw。仅启用 deck-uhid 时，SDL3 可能无法将其枚举为标准手柄；xb360 提供按键和摇杆，不提供陀螺仪。 | 56 | Deck 体感使用 hidraw。仅用 deck-uhid 时，SDL3 可能不识别标准手柄；xb360 支持按键和摇杆，不支持陀螺仪。 |
| settings/controller.rs:338 | zh-CN.toml:4742 | Release this stick and check for drift in the live input test. Increase its deadzone only until drift stops. Adjustments change the global default immediately. | 松开此摇杆，在输入测试中观察漂移。只需将死区调到漂移消失；调节会立即改变全局默认值。 | 42 | 松开摇杆检查漂移；将死区调至刚好不漂移。立即更改全局默认值。 |
| settings/controller.rs:339 | zh-CN.toml:4759 | Set the motion-capable controller on a stable surface. Open its input test and select Calibrate. No samples are taken just by opening this step. | 将支持运动感应的手柄放在平稳表面，打开对应的输入测试并选择校准。仅进入此步骤不会开始采样。 | 45 | 将体感控制器放稳，打开输入测试并选择“校准”。打开此步骤不会采样。 |
| quick_access/perf_profile.rs:126 | zh-CN.toml:4921 | Scanout was observed with a frame-generation or upscale configuration. This does not prove generated frames reached the panel. | 已观察到直出，同时游戏配置了帧生成或超分辨率。这不能证明生成的帧已送达面板。 | 38 | 已检测到直出且启用了插帧或超分；不能据此确认插帧已到达面板。 |
| quick_access/perf_profile.rs:129 | zh-CN.toml:4922 | A {cap} FPS input cap at {multiplier}x would exceed {hz} Hz. Profile and refresh settings were not changed. | 输入帧率上限为 {cap} FPS 时，按 {multiplier} 倍计算会超过 {hz} Hz。未更改配置或刷新率。 | 43.5 | {cap} FPS × {multiplier} 将超出 {hz} Hz。配置和刷新率未变。 |

次优先，不计入以上 11 项：quick_access.rs:3388“在游戏中显示叠加界面”可作“显示游戏叠加界面”，quick_access.rs:3572的“启动游戏前编译着色器”可作“启动前编译着色器”；这两项是开关，不适用带右值按钮的 42% 公式。quick_access/decky/management/controls.rs:231–236 的“安装插件（本地 ZIP）”右值为空，不能直接判为已裁切。标点：screens/controller_layout.rs:737 英文 Default、半角冒号混入中文；请用第 6 节具名整句键解决，不要在渲染后做全局 .replace()。

## 8. 复核与落地顺序

1. 先加第 1 节 2 × 4 个缺失值。再按第 4、6 节按文件命中文案移入查表；相同键复用，语境不同用独立 key。全审计清单以这些有定位的显示路径为准：235 条修订行，**268 处显示字面位置、233 个不同建议英文键**；不含第 1 节已接入查表却缺值的 2 键。日期和小数格式另有迁移说明。
2. 第 3 节逐 key 改 37 条中文；第 5 节改 106 × 3 个值。簇内同形词如 fr 的“Stable”或 es 的“Beta”在相应语境可保留，不要以“字面相同”判断译文一定有误。第 4 节若复用仍是英语的键，以第 5 节译文为准。
3. 复核操作：在四份 TOML 的解析结果上比较 key 并集/交集；以未转义花括号提取命名占位符多重集，与每个语言的 key 逐对比较；抽查右值与小数真实长度。将上述源码文件的位置逐行回查，区分绘制端使用 tr/translate 的数据项与真正二选一。在 1920×1080、100%/150% 和可调整的窄窗，实际切 zh-CN/es/fr/ru，分别查看 QAM 等宽的性能提示、长右值、控制器输入页、商店截图、OSK 和硬件页。记录是否换行、是否遮住下一项和是否真正省略；本审计未进行这些设备步骤。
4. 口径边界：全目录扫描不等于编译器级可达性证明。跳过显式测试、注释、日志、内部路径/ID、品牌、外部插件或用户数据；无法单凭字面量证明所有跨模块动态拼接、平台门控、历史缓存和外部文本都已覆盖。目录内无运行期路径/文件的名称拿嵌套实现核对，不虚构顶层目录。不要用相同值数或 10,953 个其余含字母字面量当作漏翻数。
