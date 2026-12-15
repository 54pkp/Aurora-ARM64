# Odin 3 本地分发包检查与并排回退演练

对应 [A03、A06](../../docs/odin3-game-mode.zh-CN.md)。需要 Python 3.9+ 标准库。`check.py` 有两个互斥入口。默认校验只读取明确指定的本地副本。只有 `--trial` 会写入一个全新的临时目录，而且只处理工具内建的合成短文本。两个入口都不会执行包内程序、下载文件、调用 Steam、启动 WebKit、接管手柄或修改系统会话。

## 只读检查

准备一个自有、独占、本地的临时目录，末级名为 `odin3-bundle-check-` 加 1 到 64 个 ASCII 字母、数字或短横线。目录中仅需放入已经取得的 `.tar.gz` 和同名 `.tar.gz.sha256`。如来自 GitHub Actions，使用外层 artifact 中取出的这两个文件。不要指定真实部署、个人目录、网络盘、映射盘或有其他写入者的目录。脚本不会搜索其他版本。

以下命令从仓库根运行，示例中的绝对路径要换成准备好的临时目录。

~~~sh
tool=tools/odin3-bundle-check/check.py
box=/tmp/odin3-bundle-check-demo
python3 -I -B "$tool" --sandbox "$box"
~~~

默认文件名为 `Aurora-Linux-aarch64.tar.gz`。可用 `--file bundle.tar.gz` 指定目录内的另一个文件名，不接受路径。`--sha256` 可叠加从独立可信记录取得的 64 位小写十六进制摘要。旁车文件始终必需，格式同 `sha256sum`，严格为一行小写摘要、两个空格、准确的归档文件名和 LF。`--available-bytes 0` 可以演练空间不足，只会降低可用空间估计。

校验通过时输出一行 JSON，退出码为 0。失败时退出码为 1，`action=keep-previous` 提醒保留旧版。命令行参数错误为 2。不会创建备用目录、解包、覆盖文件或改变启动入口。报告不输出本地路径、归档成员名或文件正文。

### 可选的自研 Windows 组件

常规 GitHub 构建不附带这些 DLL，检查器默认拒绝含 DLL 的归档。此处仅介绍私有包的静态验证，常规启动器仍不会启用组件。仅在两种位宽的自研组件均通过本机验收、宿主和两个组件的构建记录互相匹配后，才对这一份私有整包使用以下参数。请从已核实的外部记录准备四个摘要，不要从待验整包自行生成预期值。

~~~sh
python3 -I -B "$tool" --sandbox "$box" --file bundle.tar.gz \
  --sha256 "$BUNDLE_SHA256" \
  --guest-pins "$AURORA_EXE_SHA256" "$GUEST32_SHA256" "$GUEST64_SHA256"
~~~

| 参数 | 对应记录 |
|---|---|
| `BUNDLE_SHA256` | 合并 Sway、WebKit 和两个组件后的最终整包摘要。`host.json` 的 `aurora_sha256` 只覆盖合并前的基础包 |
| `AURORA_EXE_SHA256` | `host.json` 和 `acceptance.json` 中一致的 `host_sha256`，对应 `Aurora/aurora` 主程序。`host.json` 文件自身的摘要只供合包器核对记录 |
| `GUEST32_SHA256`、`GUEST64_SHA256` | `build.json`、`host.json` 和 `acceptance.json` 中一致的 `files` 字段，按 `steamclient32.dll`、`steamclient64.dll` 的顺序传入 |

这三个组件摘要必须互异。合包前应已核对源提交、构建记录摘要、两个 MSVC 目标和离线验收结果。检查器只读取既有的归档和旁车，不读取或认证 JSON 记录。显式模式只允许 `Aurora/` 根的两份准确文件名，每份都须为权限 0644 的常规文件，大小最多 128 MiB。检查器只对这两个路径各保留最多 64 KiB 头部，核对类型、位宽、节表范围以及完整文件摘要。`guest_pair=pinned-static-headers` 只表示静态核对通过，`provenance` 和 `runtime` 仍为 `unverified`。该选项不能与 `--trial` 一起使用。

### 证据与判定

- 分发基线为 `54pkp/Aurora-ARM64` 的 `codex/linux-arm64` 分支和 [Linux ARM64 工作流](../../.github/workflows/linux-arm64.yml)。上游 Aurora 来自 `mollie2999/Aurora`，源于 `madonchik123/SteamInRust`。保留 [MIT 许可及 SteamInRust contributors 署名](../../LICENSE)、[拼音来源与许可](../../apps/desktop/src/bigpicture/pinyin/NOTICE.txt)和 Decky 宿主的第三方 NOTICE。详见[项目说明](../../README.md)。本工具没有另加发行者签名。
- **`provenance=unverified` 始终保留。** 同包旁车能发现损坏，但可随包一起被替换。使用独立摘要时也应另行核对预期仓库、工作流、成功运行和提交。GitHub 外层产物摘要与内层 tar.gz 摘要分开记录。不能从 tar 得出发布者、授权或提交号。
- `profile=github-linux-arm64` 的包根为 `Aurora-Linux-aarch64`。按工作流白名单核对 5 个 AArch64 ELF 头、启动脚本、Decky 宿主四件套及权限、图标、说明和许可。主许可和拼音许可用本分支 LF 内容的 SHA-256 比对，合法变更需同步复核 `policy.py`。其余许可仅检查位置、非空及必要前缀。拒绝额外客户端、插件、设置文件或个人目录。结构核验无法识别允许文件内部是否夹带个人数据。
- `profile=odin3-private` 对应 [私有合包器](../odin3-bundle.py) 生成的 `Aurora` 根，额外要求标准 Sway 及其许可、构建信息、归一化元数据。可选旋转实验目录须完整。`primary_elf_headers` 在标准整包为 7，带实验版为 10，另查 WebKit 子树。检查 ELF 头、架构、程序头表范围，不作动态链接或功能验证。只接受当前受限布局，旧版缺 Decky、其他版本或新增的合法运行库文件可能需要人工复核。
- 私有包去掉 RPM 的 `.build-id` 索引后，可保留空目录 `Aurora/webkit/usr/lib`。仅接受权限 0755、UID/GID 和修改时间均为零、属主及组名为空的目录，不能含文件或子目录。950ada7 随附的 3 个 GI 类型库与 12 份 `Source.*` 许可证按确切路径、0644 常规文件和 SHA-256 核对。更新这些元数据时需重新核实摘要。基础包的允许目录未变。
- GitHub 基础包由系统提供 WebKitGTK 4.1 或 4.0，报告 `external-4.1-or-4.0-required`，不探测系统。私有整包按[网页助手](../../packaging/odin3/aurora-html-helper)路径检查 WebKitWebProcess、WebKitNetworkProcess、两种库的 4.1 SONAME 以及 injected-bundle。仅允许 WebKit 子树中同名库指向包内直接版本文件的相对链接。`private-4.1-layout` 仅说明这些文件符合静态检查。Decky 用的 GTK 4 / WebKitGTK 6.0 独立标为未核验。
- `estimated_extra_bytes` 按每个常规文件向上取整到 4 KiB，另为每个成员预留 4 KiB，并加 16 MiB 余量。在沙箱所在卷估算，不扣除旧版或现有归档。未验证 inode、配额、文件系统实际分配或并发占用，不能保证写入一定成功。

### 失败处理

| 输出示例 | 建议 |
|---|---|
| `invalid-sidecar`、`pin-mismatch`、`digest_mismatch` | 停止试用，复核同一次构建的文件名、旁车和独立摘要 |
| `local_io`、`local_link`、`local_changed` | 核对本地独立副本与权限。拒绝链接、重解析点、多硬链接和读取时变动 |
| `gzip_*`、`tar_*`、`pax_*`、`*_limit` | 拒绝损坏、截断、附加数据、危险路径或不兼容格式。不要绕过检查直接解包 |
| `missing-component`、`wrong-elf-target`、`notice-mismatch` | 复核产物、目标架构和对应许可。保持原有版本 |
| `webkit-incomplete`、`webkit-link`、`unexpected-webkit-file`、`webkit-metadata-mismatch` | 不接受不完整私有运行库。保留原有入口，单独排查网页功能 |
| `not-enough-space` | 对比可用空间和估算值。不得依靠先删除可用版本腾空间 |

归档校验按单一 gzip 流读取，每次最多展开 64 KiB。压缩上限 512 MiB、总展开 2 GiB、单文件 512 MiB、成员 16,384 个。接受普通 GNU tar、USTAR、受限 Python PAX 长路径。拒绝含糊扩展、稀疏文件、设备、FIFO、硬链接、穿越、重复或大小写冲突、父路径类型冲突和非规范填充。只读文件检查依赖可信独占父目录，无法完全隔离并发祖先目录替换，也无法自动识别所有挂载或网络映射。

## 并排版本与回退演练

选择已有的私有临时父目录。末级目录必须尚不存在，以 `odin3-bundle-trial-` 开头，后缀仅用 ASCII 字母、数字或短横线。无需任何分发包，不得与 `--sandbox` 或包参数混用。

~~~sh
python3 -I -B tools/odin3-bundle-check/check.py --trial /tmp/odin3-bundle-trial-demo
~~~

1. 工具独占新建沙箱和随机子目录。只在这里生成合成 tar.gz，使用同一解析器、4 成员及 64 字节单文件上限，从已核验的完整短文本写出两份 `.fixture`。目录和文件名固定，绝不从归档路径选择写入目的地。旧版、新版、半成品、损坏副本及合成账号与设置分别保留。
2. `current` 表示本次尝试，`confirmed` 表示最近确认可用的版本。每次先将临时文本标记写完并刷新，再于同一目录用 `os.replace` 替换单个标记。发生中断时忽略临时文件，按 `confirmed` 恢复。新版就绪后才确认。两个标记不是一次原子事务。
3. 10 个场景依次覆盖旧版基线、空间不足、文件损坏、替换前中断、替换后未确认、异常退出、旧版也无法启动时回桌面、重试成功、网页故障仍进入本地库、显式回退到旧版。最后一个场景先核对旧版内容、切换到旧版并模拟就绪，再将 `confirmed` 复位到旧版。
4. 检查 `scope=synthetic`、`executed=false`、`rollback=old` 以及四个保留与释放字段。`current` 和 `confirmed` 均应是 `old`。异常时尽力恢复到已确认标记，实际 I/O 失败会返回非零，不能当作恢复成功。演练保留新沙箱供检查，同名重跑直接拒绝，重试整轮须另选新名称。

这些结论仅适用于合成文件和状态机。未启动真实软件、加载网页组件、切换系统桌面、占用或释放真实手柄，也未验证断电持久性。不能据此将 A03 或 A06 标为实机通过。

## 运行测试

~~~sh
python3 -I -B -m unittest discover -s tools/odin3-bundle-check -v
~~~

测试仅在临时目录生成合成样本，复用仓库内两份公开许可，并静态对照现有打包器的应用清单。可以为测试进程指定 `TMPDIR`（Windows 也可用 `TEMP` 和 `TMP`）到自有临时目录。建议在 Linux ARM64 另行复跑目录描述符、权限和中断测试。
