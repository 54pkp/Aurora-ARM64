#!/usr/bin/env python3
"""Check the upstream desktop matrix in a source archive, without Git or network."""
import argparse
import hashlib
import re
import sys
from pathlib import Path

DOC = "docs/odin3-core-coverage.zh-CN.md"
REV = "790e7cd5e23f5a1e08602413d6f3c11bc94449c3"
SOURCE = f"https://github.com/mollie2999/Aurora/blob/{REV}/README.md#status"
# Upstream Status, in order. Each line is name<TAB>score, UTF-8, LF, no final LF.
DIGEST = "cc69e04e73b789737ba84168dc4419eb1e90a978479c894eef13ade4590fc224"
LINK = re.compile(r"\[[^\]\n]+\]\(([^()\s]+)\)")
SUMMARY = "19 项有不同程度的支持，2 项明确不支持"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def columns(line):
    require(line.endswith("|"), f"missing final | in {line[:60]}")
    return [s.strip() for s in line[1:-1].split("|")]


def baseline(readme):
    sections = re.split(r"^## Status[ \t]*$", readme, flags=re.M)
    require(len(sections) == 2, "README.md: expected one Status section")
    section = re.split(r"^## ", sections[1], maxsplit=1, flags=re.M)[0]
    table = [s.strip() for s in section.splitlines() if s.strip().startswith("|")]
    require(len(table) == 23 and columns(table[0])[:2] == ["Steam desktop feature", "Aurora / 1"],
            "README.md: expected 21 Status rows")
    rows = [tuple(columns(s)[:2]) for s in table[2:]]
    data = "\n".join("\t".join(pair) for pair in rows)
    require(hashlib.sha256(data.encode("utf-8")).hexdigest() == DIGEST,
            f"README.md: module names or scores differ from {REV}")
    return dict(rows)


def check(readme, doc, is_file):
    expected = baseline(readme)
    require(SUMMARY in doc, f"{DOC}: missing 19 + 2 summary")
    links = set()
    seen = set()
    excluded = False
    supported = 0
    for number, raw in enumerate(doc.splitlines(), 1):
        line = raw.strip()
        where = f"{DOC}:{number}"
        targets = LINK.findall(line)
        require(len(targets) == line.count("]("), f"{where}: malformed link")
        for target in targets:
            if target != SOURCE:
                require(re.fullmatch(r"(?:\.\./)?[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*", target)
                        and ".." not in target.split("/", 1)[-1].split("/"),
                        f"{where}: unsupported link {target}")
                path = target[3:] if target.startswith("../") else "docs/" + target
                require(is_file(path), f"{where}: missing local file {target}")
            links.add(target)
        if line.startswith("## "):
            excluded = line == "## 上游明确不支持的两项"
        if not line.startswith("|"):
            continue
        cells = columns(line)
        require(len(cells) == 6 and all(cells), f"{where}: expected six nonempty columns")
        name, score, entry = cells[:3]
        if name in ("上游英文原名", "---"):
            continue
        require(name in expected and name not in seen, f"{where}: unknown or repeated {name}")
        require(score == expected[name], f"{where}: {name} expected {expected[name]}, got {score}")
        require(excluded == (score == "0"), f"{where}: wrong support section for {name}")
        require(any(t.startswith("../") for t in LINK.findall(entry)), f"{where}: missing source link")
        seen.add(name)
        supported += int(not excluded)
    require(seen == set(expected), f"{DOC}: missing {sorted(set(expected) - seen)}")
    require((supported, len(seen) - supported) == (19, 2), f"{DOC}: expected 19 + 2")
    require({SOURCE, "parity.md", "odin3-game-mode.zh-CN.md"} <= links,
            f"{DOC}: missing upstream, parity or game-mode reference")
    return len(links) - 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", required=True)
    parser.parse_args()
    root = Path(__file__).resolve().parents[1]

    def local_file(path):
        target = (root / path).resolve()
        target.relative_to(root)
        return target.is_file()

    try:
        count = check((root / "README.md").read_text(encoding="utf-8-sig"),
                      (root / DOC).read_text(encoding="utf-8-sig"), local_file)
    except (ValueError, OSError, RuntimeError) as error:
        print(f"core coverage: {error}", file=sys.stderr)
        return 1
    print(f"OK: 21 modules (19 supported to varying degrees + 2 excluded), {count} local links")
    return 0


if __name__ == "__main__":
    sys.exit(main())
