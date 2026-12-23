# D04.11 原装管理页：真操作采证（专用 QA，用于 #4）

不依赖 test-only egui Harness。只有实际操作员才能通过原装 QAM 确认；脚本不发送按键、读写 Loader、安装/重载插件或启动/重启服务。不要在日常会话、真账号、原装常用插件或 NPU 上运行。本轮交付只跑合成证据，D04.11 仍 FAIL/NO-GO。

1. 先执行 `python3 -B d0411_route_qa.py plan`。只在独占实验设备、隔离普通用户和专用 dummy 插件测试；预先准备同名的旧好版与已有审核的坏 ZIP，并备份目标、副本与见证状态，留好人工复原路径。记录候选二进制 commit 与 SHA-256、审核的规范目录摘要（不是 ZIP 容器 SHA）、加载器版本和代码身份。仅在隔离会话启动已批准的只读观察器，且覆盖全窗：真实 UI 输入/路线、Loader 写计数与版本/状态、目标与邻居的代码摘要/权限/磁盘代次，以及独立后端进程启动和可归属心跳。不新增探针权限，不用真实账号数据。
2. 用同一普通用户、活动 Wayland 会话的独立操作台启动只读采集，保持 Odin 原装 UI 始终前台，勿切焦点取证。每个阶段运行 `python3 -B d0411_route_qa.py capture d0411-lab1 PHASE --isolated-fixture --delay 15`。脚本在约定时刻读取当前 DSI-1 1920×1080 一帧，写私有新目录 `~/agy-qa-output/d0411-lab1/`，失败不覆盖；在一次确认中无法及时拍到前后状态时，用新的隔离 run，不沿用旧帧。
3. 按序拍 `baseline` → `review-cancel` → `cancelled` → `review-confirm` → `outcome` → `refreshed`。QAM → Decky → 管理插件 → dummy 详情 → 升级（本地 ZIP）→ 文件选择 → 原生审核（核对名称、当前/目标版本、摘要）。先实际取消，证明磁盘活跃包、权限与 Loader 无写；再次通过管理页选择同一文件，待下一帧以原生焦点移到“升级”，实际确认一次，记录宿主结果。通过新鲜的 UI Refresh 核对读回；验证管理/外层 Picker 没有沿用错包或虚假成功。不要调用直接 RPC，不人工重试写入把失败洗成健康。
4. 运行 `python3 -B d0411_route_qa.py template d0411-lab1`，根据实际独立证据填入同目录 `observations.json`。五次原生动作的单调纳秒时间必须各落在相邻采集窗口之间；截图或高亮不代替输入/路线证据。脱敏原始 trace 的 SHA-256 对应 UI、Loader、磁盘、后端各通道；勿上传原始截图或私人路径。 `neighbor_*_sha256` 是稳定的邻居状态摘要，不含采集时间。候选代次、恢复代次及 grant epoch 分别记录；`cancel_writes` 不含只在暂存区的预览文件。独立 heartbeat 必须是本次恢复后探测到、同目标代码和同一新鲜 PID/启动身份的递增采样；不能用 Loader 的 Installed/Loaded、总进程 PID 或旧心跳文件顶替。如果实际证据只有磁盘回读或后端未启动，写未证/留空，不能自填健康。
   - `observations.json` 现用 schema 2。保留同一 boot 的独立脱敏证据：旧版包与进程身份摘要、进程真实启动单调 ns、基线活心跳；候选发布时间、同一次受监督的 reload 时间及 attempt 摘要、对应候选摘要/代次与 `launch_failed` 或 `exited_before_ready` 终态、磁盘恢复时间。attempt 摘要必须来自可核的同一调用标识，不得拿包名、ACK、超时或人工勾选替代。
   - 恢复实例必须在见证的磁盘恢复后启动，其身份摘要（boot、PID、启动身份）与基线不同，且绑定恢复盘代次和精确旧包。仅在同一新实例上记录两次源头递增心跳（不是旧文件的读取时间）。缺 Loader 终态或进程启动见证就留空，不迁移 v1 的失败布尔值；先独立核验原始记录再决定验收。
5. `python3 -B d0411_route_qa.py check d0411-lab1`：缺证/跨会话→exit 2 `UNKNOWN`，矛盾→exit 1 `NO_GO`，齐全→exit 0 `REVIEW_READY`，仍需人工核对原始脱敏证据，脚本从不置 PASS。失败/未知先保留证据，根据已准备的实验室复原计划恢复旧版与隔离会话；工具不会代做恢复。

恢复后 Refresh 独立负例：只在隔离替身 Loader 中保留对失败候选的旧清单；再做版本一致但运行禁用位和已保存禁用位不一致的记录。原生管理页点 Refresh，预期不发布这两份目录，退出后外层 Picker 不沿用失败候选。最后让两源与本地包、事务账本对齐，重新从原生行 Refresh；可查看新清单，但保留磁盘恢复/后端未验证提示且不得重放 reload 或清隔离。记录刷新前后磁盘、权限、备份及 Loader 写计数；一致清单不代替同实例心跳。不改变主验收状态。

离线自测：`python -B -m unittest -v test_d0411_route_qa`。在批准的 ARM64 CI 上跑独立 `d0411_zip_confirm_stale_loader_source_never_publishes_or_reloads`、`d0411_zip_confirm_disabled_loader_source_never_publishes_or_reloads`、`d0411_zip_late_loader_readback_is_not_published_or_replayed`、`d0411_zip_manual_refresh_reconciles_disk_and_loader_without_replaying`、`d0411_zip_review_cancel_preserves_disk_and_saved_grants`、`d0411_zip_ack_import_readback_keeps_backend_health_unknown_and_isolated`、`d0411_zip_ack_only_restores_the_witnessed_disk_backup_without_replay` 与 `d0411_zip_back_after_disk_publish_retires_the_old_view`；仍不等于实机。

另做独立前置负例：隔离 Loader 的只读清单在打开审核后、确认前报告不同的当前版本，或保持版本但任一运行清单/已保存禁用配置显示禁用，磁盘仍保持原件。已禁用的插件不应提供会重载的 ZIP 升级入口；不得为通过测试而启用真实插件。只能经原生管理页确认一次。应显示前置条件已变，写入、重载、补偿均为零；不得沿用旧 Picker，也不要与恢复主链混录。正常分支分别记录选择时与确认前的 Loader 版本及发布后的回执；前置只读一致不是进程健康。

另录预览取消负例（独立隔离 run，不混进 schema 2 主链）：从原装管理页选中 dummy → Upgrade (Local ZIP) → 同一审核 ZIP，趁“正在验证”而未出现确认页时实际按 B（另一路使用可见的 Back 行）回到清单；记录输入和退出帧，再等待预览可能结束并记录清单及焦点，确认未弹出旧审核。保留稳定的目标及邻居磁盘摘要、代次、权限摘要和 Loader 写计数；全部必须不变，不能把仅暂存区创建/清理当作包写，也不允许额外 reload/补偿。随后正常重新选择才能进入新的审核。若当时已出现确认页，另录审核取消，不替代预览取消。CI 隔离回归 `d0411_back_drops_queued_zip_review_before_return_to_catalog` 和 `d0411_back_retires_pending_preview_receiver_before_worker_returns` 不等于实机通过。

独立手动 rollback 观察（不是自动恢复主链，不能增加其 PASS）：只在专用替身 Loader 会话明确选择待恢复 dummy 的原生 Roll back plugin 审核。确认一次，核对精确备份摘要/权限代次。分别记录单次 reload 收到 import 与仅 ACK/超时的分支；后者不得显示候选清单或回写失败候选盘。Refresh 只读，先以不同版本/禁用状态的旧清单验证拒绝，再让清单与当前恢复包账本一致；仍显示后端未验证，不清隔离、不重载、不逆转磁盘恢复。录下该插件名、盘/Loader 代次、唯一写计数、退出管理页外层 Picker 状态。若无独立候选终态/新实例心跳，D04.11 仍 FAIL，手动 rollback 不能填充上一批自动恢复的 schema 2 证据。

独立隔离 Loader 负例：原生确认前源清单正常，发布后新 reload 连接的只读快照报告换版/任一运行或保存禁用位变化（或者读期间收到生命周期广播）。新连接必须零 reload，原事务只做见证匹配的盘补偿，不发布旧候选清单、不重放。分别记录确认前与新连接的来源、时间、写计数、恢复盘代次。只读门不证明后台进程或事务身份；使用独立替身，未真机测试不得记 D04.11 PASS。
依据：Decky Loader v3.3.1 [loader.py](https://raw.githubusercontent.com/SteamDeckHomebrew/decky-loader/v3.3.1/backend/decky_loader/loader.py) 的 get_plugins 查询 wrapper 内存字段，[plugin.py](https://raw.githubusercontent.com/SteamDeckHomebrew/decky-loader/v3.3.1/backend/decky_loader/plugin/plugin.py) 的 PluginWrapper 构造时读取包版本。若 hot reload 等已换 wrapper 或 Loader 实现语义变化，前置门保守拒绝；快照不保障两次读之间原子性或证明新后台就绪。真实 D04.10 正常升级也必须复核此新门，不能以隔离回归代替。

盘见证独立负例：新 dispatch 连接的只读来源核验已经通过，但候选盘摘要或事务/权限代次在提交后被替换，或盘见证读取期间收到生命周期广播、原 view 退休。前置 gate 必须在唯一 reload 之前拒绝，磁盘补偿若见证已失效也不得覆盖替代状态；原 Loader 清单不发布。记录两次只读结果、唯一写计数、原提交及当前盘摘要和代次、隔离 UI 回执。该 gate 不能把来源读取和文件读取变成外部 Loader 的原子事务；仍需 D04.10 正常路径和 D04.11 真正受监督后端终态/恢复新进程的实机证据。
