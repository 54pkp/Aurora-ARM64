# Decky 原插件界面回归测试

独立测试工程使用一份合成 API 2 模块和进程内 WebSocket。它会编译当前工作树中的页面会话、标准插件调用、渲染器和触摸映射代码。所有场景都不需要登录，不枚举用户的插件，不读取 Loader 令牌，不监听端口。

## 本机快速检查

从仓库根目录执行。第一条只依赖 Python 3.9 及以上，验证旧版本、包内文件、输出路径和结果校验等保护措施。第二条使用仓库支持的 Rust 工具链和已缓存的 Cargo 依赖，Windows 和 Linux 均可运行，无需 ARM64 交叉编译器、Node 或 WebKit。

```sh
python3 -I -B tools/odin3-decky-host-check/test_check.py
python3 -I -B tools/odin3-decky-host-check/check.py --local-only
```

Windows 可以把 `python3` 换成 `python`。所有 Cargo 命令都使用独立工作区、锁文件和 `--locked --offline`。驱动默认把测试编译缓存放在 `target/odin-decky-check-build`，忽略外部的 `CARGO_TARGET_DIR`。如需共用另一份独立测试缓存，可将 `ODIN3_DECKY_CHECK_TARGET_DIR` 指向仓库 `target/` 内专用子目录。

- 触摸测试只在库的测试目标中引入生产 `host/touch.rs` 的单元测试，另检查 1.5 倍显示比例下的页面边界坐标。它不会启用产品其余模块的网络集成测试。
- 进程内通道验证自动授权被拒绝、单次授权、重复使用授权、跨插件事件隔离和关闭。没有业务调用时应收到 2 个 ACK，执行一次业务调用时应收到 5 个 ACK。
- 成功时最后一行 JSON 显示 `touch=passed`、`wire=passed`、`arm64=not-built` 和 `webkit=not-run`。这一步只验证 Rust 逻辑。

有 Node 24 和 `packaging/odin3/decky/node_modules` 本地依赖时，另运行现有的前端测试，覆盖焦点、键盘回复、取消手势和传输。这组命令只执行仓库内的合成用例。

```sh
(
  cd packaging/odin3/decky
  node --test services/services.test.mjs ui/ui.test.mjs keyboard.test.mjs transport.test.mjs requests.test.mjs
)
```

## 构建独立 ARM64 测试包

除本机检查条件外，需要可用的 `aarch64-unknown-linux-gnu` 工具链和链接器，并已按前端锁文件准备好本机平台的 Node 依赖。测试脚本不运行包管理器，不自动下载缺少的依赖。

```sh
work=$(mktemp -d)
python3 -I -B tools/odin3-decky-host-check/check.py --out "$work/check"
```

`--out` 必须指向尚不存在的目录。工具把前端源码、原始 `build.mjs` 和依赖复制到测试缓存内的临时目录，核对已安装版本后重新编译。构建结束后自动清理临时目录。它不会读写正式的 `packaging/odin3/decky/dist`。两份 `start-host` 脚本须使用 LF 换行。

若还要检查刚构建好的 Aurora 安装包，使用以下命令。要求 `libexec/decky` 只包含 `start-host`、`bridge.py`、`host.js` 和 `NOTICE`，并与当前源码及独立重建的前端逐字节相同。即使工作区保留了上次构建的旧页面，也会拒绝对应的旧安装包。

```sh
python3 -I -B tools/odin3-decky-host-check/check.py \
  --host dist/Aurora-Linux-aarch64/libexec/decky \
  --out "$work/package-check"
```

输出包含 `odin3-host-check.tar.gz`、同名 `.sha256` 文件和已展开的 `stage/`。测试包独立于正式发布包。驱动核对 AArch64 ELF、嵌入脚本、归档路径、内容和 SHA-256。归档使用固定顺序、时间戳和权限。不同 Rust 工具链或构建路径可能改变 ELF 摘要。默认只构建，结果为 `arm64=built` 和 `webkit=not-run`。

## 在 ARM64 Linux 上测试 WebKit

在上述构建命令中追加 `--run` 即可编译后立即运行。运行需要普通用户、允许非特权隔离的 bubblewrap、GTK4 Broadway、D-Bus 工具、Python GI、WebKit 6.0 和中文字体。预检在独立命名空间中查询 GTK 和 WebKit 类型库。环境或输入不合要求时返回 2，编译、执行或结果校验失败返回 1。五个场景都符合预期时才会报告 `webkit=passed`。不会退回真实桌面或真实 Loader。

如已有可信的预编译测试包，设备本身无需 Rust 或 Node。在测试包所在目录核对 SHA-256 并解包到新的临时目录。

```sh
set -eu
sha256sum -c odin3-host-check.tar.gz.sha256
work=$(mktemp -d)
tar -xzf odin3-host-check.tar.gz -C "$work"
(
  cd "$work"
  sha256sum -c SHA256SUMS
  timeout 110s ./odin3-host-check
)
```

可给测试程序追加 `--png`，结果中的 `cases[1].frame.png_base64` 会包含合成中文页面。程序默认不保存截图，拒绝名称、包装器或页面与编译时不匹配的包。不要把测试程序复制进生产应用目录。

## 五个场景

1. 在确认框挂起时关闭页面，投递迟到的同意。确认连接没有发出业务调用。
2. 重开同名页面，从 1 重新编号。旧通道必须失效。拒绝第一个请求，再批准第二个请求。分别重复提交决定，业务调用仍只有一次。插件只应收到自己的事件。检查 egui 帧中六个汉字、重复首字和替代字形的像素差异，再发送返回键并等待返回通知。
3. 页面复用待确认请求的 ID 并改变调用参数。页面必须终止，业务调用为零。
4. 页面将待确认请求的 ID 用于服务请求。必须在调用服务前终止，并撤销待确认请求。
5. 在合成模块中提前触发原始请求超时回调。确认取消经过 WebKit、Python 和 Rust，原生界面收到过期事件。此时再同意不会送到 Loader，返回键仍有效。

五次都要求观察到挂载、预期命令、宿主 `dispose`、合成模块 `onDismount` 回执和干净退出。观察器按字节转发原始流，未改写的桥接文件在测试包的 `libexec/decky/real` 下。

## CI 与覆盖范围

[ARM64 工作流](../../.github/workflows/linux-arm64.yml)先获取锁定的依赖，再离线运行测试，核对实际发货的前端和重新编译的前端。独立测试产物名为 `Odin3-Decky-Host-Check`，不随主程序分发。GitHub runner 上的常规构建不含 WebKit 设备测试。需要在掌机隔离环境执行以上命令并检查五个场景的回执。

`build.rs` 以语法树选取正式父模块的声明和少量协议函数，缺项或重复时构建失败。程序直接编译 `host/runtime.rs`、`loader/standard.rs` 和 `renderer.rs`，以 `fixture=false` 运行。连接器使用 `tokio::io::duplex`，测试替身只提供合成模块、固定上下文、模拟服务和内存通道。没有引入产品的 Loader 发现、认证、TCP 连接和用户目录访问代码。

测试向 Rust 控制通道直接发送决定，没有通过真机按钮操作授权界面。触摸映射、前端焦点和手柄键盘分别由单元测试覆盖。五个端到端场景不覆盖实体触屏、输入法完整交互、真实插件硬件设置、登录和所有多线程时序。字形差异检查不能代替人工辨读。
