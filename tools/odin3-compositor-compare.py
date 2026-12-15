#!/usr/bin/env python3
"""离线对照 Odin 3 内屏和隔离测量，输出中文 Markdown 或 JSON。"""

import argparse
import json
import sys
from pathlib import Path

from odin3_compare import compare, render


def unique_keys(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("输入包含重复字段")
    return obj


def load(path):
    try:
        text = path.read_text(encoding="utf-8-sig")
        return json.loads(text, object_pairs_hook=unique_keys)
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise ValueError("无法读取 UTF-8 JSON 文件") from exc


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path, help="每个文件为独立批次")
    parser.add_argument("--json", action="store_true", help="输出结构化摘要")
    args = parser.parse_args()
    try:
        result = compare(load(p) for p in args.files)
        print(json.dumps(result, ensure_ascii=False, allow_nan=False, indent=2)
              if args.json else render(result))
    except ValueError as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
