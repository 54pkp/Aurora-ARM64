# Decky 中文键盘隔离检查

只需同目录的 `check.py`、`probe.mjs` 和 Python 3.9 以上标准库。无需安装测试插件。先在仓库根目录检查录制协议，成功时 `webkit` 为 `not-run`。

~~~sh
python3 -I -B tools/odin3-decky-keyboard/check.py --self-test
~~~

在普通用户的 ARM64 Linux 上，使用已校验来源和摘要、解压到当前目录的正式包。保留工具目录相对位置。需要系统已具备正式宿主的 bubblewrap、GTK4 Broadway、D-Bus、Python GI 和 WebKit 6.0 运行环境。

~~~sh
python3 -I -B tools/odin3-decky-keyboard/check.py \
  --host "$PWD/Aurora-Linux-aarch64/libexec/decky"
~~~

可追加 `--host-js-sha256 "$HASH"`，其中 HASH 取同版 CI 的 `host_js_sha256`。脚本核对固定的启动器、桥接脚本和合成页面摘要，使用包内原始 start-host。不得指向独立测试包的观察器。隔离失败即退出。只用管道，不连接 Loader、不读取凭据、不回应服务或插件调用，不保存截图和输入内容。

标准输出是一行 JSON。正式验证要求退出码 0、`ok=true` 且 `webkit=passed`。失败看 stage 和 error。退出码 2 表示参数、预检或启动失败，1 表示运行或校验失败。

检查 9 次打开、5 次网页撤销、3 次取消、7 个迟到回执、13 个保护字段零请求、一次中文确认，以及焦点切换、重开、路由、隐藏、卸载和进程退出。合成页面校验 UTF-16 选区、光标、DOM 与 React 的事件次数。驱动模拟原生键盘的最终回复，不覆盖手柄硬件、Rust 拼音选词或真实插件。
