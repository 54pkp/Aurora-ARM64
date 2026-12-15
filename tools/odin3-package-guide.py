#!/usr/bin/env python3
"""Write the two Linux ARM64 quick starts into a fresh staging directory."""

import argparse
import re
import stat
from pathlib import Path


REPO = "https://github.com/54pkp/Aurora-ARM64"
STANDARD = """```sh
sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256 &&
tar -xzf Aurora-Linux-aarch64.tar.gz &&
cd Aurora-Linux-aarch64
```"""
PREVIEW = """```sh
./aurora --separate --demo --no-local --no-auto-login --lang={lang} --steam-deck=window
```"""


def guides(sha):
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or sha == "0" * 40:
        raise ValueError("expected a full lowercase Git commit SHA")
    blob = f"{REPO}/blob/{sha}"
    tree = f"{REPO}/tree/{sha}"
    return {
        "README.md": f"""# Aurora for Odin 3 · Linux ARM64 quick start

English · [简体中文](README.zh-CN.md)

This development preview targets AYN Odin 3 with Armada Linux. Use a terminal in
your existing ARM64 Linux desktop as a regular user. Keep your current launcher
available. If you already extracted the package, open a terminal in the folder
containing this file and go to step 2.

## 1. Verify and extract

**Standard package.** Unzip the GitHub Actions download into a fresh folder.
Open a terminal there with the `.tar.gz` and its `.sha256` file side by side.

{STANDARD}

**Handheld bundle.** Use the two matching filenames supplied with the bundle
in the first two commands and finish with `cd Aurora`. Stop if verification
fails. The checksum detects corruption. Check the download source separately.

## 2. Preview the interface

{PREVIEW.format(lang="en")}

Expect a window with sample games. This works offline without signing in.
These three demo flags together use temporary preferences, skip saved accounts
and the local Steam library scan, and block remote artwork and Store requests.
Some images will be missing. This preview does not isolate the whole system
from the network.

For Simplified Chinese, replace `--lang=en` with `--lang=zh-CN`. If characters
appear as boxes, check `fc-match 'sans:lang=zh-cn'`. Make sure the system has
a Chinese font such as Noto Sans CJK SC, then reopen Aurora.

## 3. Start Aurora

Quit the demo first. Run `./launch-aurora --no-auto-login` to choose an
account. For later launches, `./launch-aurora` uses your saved sign-in settings.
The launcher uses your selected language and falls back to Simplified Chinese.
Use `./launch-aurora --lang=en` for English just this time.

## Runtime notes

- Keep the extracted folder together. Controllers use system SDL3. On X11,
  make sure `libxkbcommon-x11.so.0` is available.
- For in-game web pages, the standard package uses system WebKitGTK 4.1 or 4.0.
  The handheld bundle adds Sway and WebKitGTK 4.1. Its web helper uses Bubblewrap.
- Decky pages in either package need GTK 4 Broadway, WebKitGTK 6.0, Python 3
  with GI, D-Bus tools and Bubblewrap. Decky Loader is separate.

[Source at `{sha}`]({tree}) · [Full README]({blob}/README.md) · [Upstream desktop project]({blob}/README.md#upstream-overview)

[Wayland sessions (中文)]({blob}/docs/odin3-wayland.zh-CN.md) · [Decky requirements (中文)]({blob}/docs/odin3-decky-host.zh-CN.md)
""",
        "README.zh-CN.md": f"""# Odin 3 版 Aurora · Linux ARM64 快速开始

[English](README.md) · 简体中文

这是面向搭载 Armada Linux 的 AYN Odin 3 的开发预览版。请在现有的 ARM64 Linux 桌面中以普通用户身份打开终端，保留当前启动器。若已解压，请在这份说明所在的目录打开终端，从第 2 步开始。

## 1. 校验并解压

**常规包**由 GitHub Actions 提供。将下载的外层 ZIP 解压到一个新目录，确认 `.tar.gz` 和对应的 `.sha256` 文件在同一目录，再在该目录打开终端。

{STANDARD}

如果拿到的是**掌机整包**，把前两条命令中的文件名换成整包随附的两个文件名，最后一条改为 `cd Aurora`。校验失败时请停止操作。校验和能发现文件损坏，下载来源还需另行核实。

## 2. 预览界面

{PREVIEW.format(lang="zh-CN")}

应当会打开一个显示示例游戏的窗口。可以离线预览，无需登录。同时使用这三个演示参数时，Aurora 使用临时设置，跳过已保存账号与本机 Steam 游戏库扫描，停用在线封面和商店请求。部分封面会留空。其他系统服务仍可能联网。

如果汉字显示为方框，可用 `fc-match 'sans:lang=zh-cn'` 查看系统匹配的字体。请确保系统有支持简体中文的字体，例如 Noto Sans CJK SC，然后重新打开 Aurora。若要预览英文，把 `--lang=zh-CN` 换成 `--lang=en`。

## 3. 启动 Aurora

先退出演示，再运行 `./launch-aurora --no-auto-login` 选择账号。以后可用 `./launch-aurora` 按已保存的登录设置启动。启动器优先采用已选语言，没有有效选择时才使用简体中文。若只想本次使用简体中文，可运行 `./launch-aurora --lang=zh-CN`。

## 运行依赖

- 请保留完整的解压目录。手柄使用系统 SDL3。X11 环境需要 `libxkbcommon-x11.so.0`。
- 游戏内网页助手在常规包中使用系统 WebKitGTK 4.1 或 4.0。掌机整包另含 Sway 和 WebKitGTK 4.1，整包的网页助手需要 Bubblewrap。
- 两种包的 Decky 页面都需要系统提供 GTK 4 Broadway、WebKitGTK 6.0、Python 3 及 GI、D-Bus 工具和 Bubblewrap。Decky Loader 需另行准备。

[本次构建的源码 `{sha}`]({tree}) · [完整说明]({blob}/README.zh-CN.md) · [上游桌面项目]({blob}/README.zh-CN.md#上游项目)

[Wayland 会话]({blob}/docs/odin3-wayland.zh-CN.md) · [Decky 运行依赖]({blob}/docs/odin3-decky-host.zh-CN.md)
""",
    }


def write_guides(sha, out):
    """The caller owns an empty, private staging directory. Never overwrite files."""
    pages = guides(sha)
    info = out.lstat()
    if (
        not stat.S_ISDIR(info.st_mode)
        or getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
        or any(out.iterdir())
    ):
        raise ValueError("expected an existing empty directory without a link")
    for filename, text in pages.items():
        with (out / filename).open("xb") as stream:
            stream.write(text.encode("utf-8"))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--sha", required=True, help="40-character lowercase Git commit SHA")
    parser.add_argument("--out", required=True, type=Path, help="existing empty directory")
    args = parser.parse_args()
    try:
        write_guides(args.sha, args.out)
    except ValueError as error:
        parser.error(str(error))
    except OSError:
        parser.error("cannot write the package guides in the requested directory")


if __name__ == "__main__":
    main()
