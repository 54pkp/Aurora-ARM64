#!/usr/bin/env python3
"""Rebuild Aurora's offline Pinyin data. Python 3.9+, standard library only.

Run from the repository root: python apps/desktop/src/bigpicture/pinyin/generate.py
Pass --offline to require pre-downloaded, checksum-verified archives.
No part of this script is run when compiling or using Aurora.
"""
import argparse
import hashlib
import io
import re
import tarfile
import unicodedata
import urllib.request
import zipfile
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCES = {
    "Unihan.zip": (
        "https://www.unicode.org/Public/17.0.0/ucd/Unihan.zip",
        "f7a48b2b545acfaa77b2d607ae28747404ce02baefee16396c5d2d7a8ef34b5e",
    ),
    "jieba-0.42.1.tar.gz": (
        "https://files.pythonhosted.org/packages/c6/cb/18eeb235f833b726522d7ebed54f2278ce28ba9438e3135ab0278d9792a2/jieba-0.42.1.tar.gz",
        "055ca12f62674fafed09427f176506079bc135638a14e23e25be909131928db2",
    ),
}


def source(name, args):
    url, digest = SOURCES[name]
    path = args.cache / name
    if path.exists() or args.offline:
        data = path.read_bytes()
    else:
        with urllib.request.urlopen(url, timeout=90) as stream:
            data = stream.read()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"Checksum mismatch for {name}")
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    return io.BytesIO(data)


def spelling(value):
    # Remove tones, keeping the difference between u and ü on an ASCII keyboard.
    raw = unicodedata.normalize("NFD", value).replace("u\u0308", "v")
    return "".join(c for c in raw if "a" <= c <= "z")


def records(archive, filename, wanted):
    with archive.open("Unihan_" + filename + ".txt") as lines:
        for raw in lines:
            if raw.startswith(b"U+"):
                code, field, value = raw.decode().strip().split("\t")
                if field in wanted:
                    yield chr(int(code[2:], 16)), field, value


def readings(archive):
    # Limit single-character suggestions to the common, standard PRC inventory.
    allowed = {c for c, _, _ in records(archive, "OtherMappings", {"kTGH", "kGB0"})}
    common, valid = {}, defaultdict(set)
    freq = defaultdict(Counter)
    for c, field, value in records(archive, "Readings", {"kMandarin", "kTGHZ2013", "kHanyuPinlu"}):
        if c not in allowed:
            continue
        if field == "kMandarin":
            common[c] = spelling(value.split()[0])
            valid[c].add(common[c])
        elif field == "kTGHZ2013":
            for entry in value.split():
                valid[c].add(spelling(entry.split(":")[1]))
        else:
            for tone, count in re.findall(r"([^\s(]+)\((\d+)\)", value):
                key = spelling(tone)
                valid[c].add(key)
                freq[c][key] += int(count)
    return common, valid, freq


# Use context for high-impact polyphones. These apply to words only.
BASE = dict(地="di", 长="chang", 嗯="en", 谁="shei")
CONTEXT = {
    "行": ("hang", "银行 行业 外行 行家 行列 行情 行号 行长 商行 各行 排行 内行 央行 行会 行话"),
    "重": ("chong", "重新 重启 重来 重置 重复 重装 重试 重玩 重生 重建 重叠 重逢 重庆 重做 重写 重构 重组 重播 重回 重演 重返 重现 重温 重开 多重 双重 重重"),
    "长": ("zhang", "成长 校长 部长 长大 增长 队长 市长 村长 组长 团长 家长 长老 长官 会长 首长 局长 长辈 厂长 站长 军长 师长 营长 旅长 院长 处长 所长 馆长 船长 连长 科长 县长 省长 行长 总长 长高 生长"),
    "乐": ("yue", "音乐 乐器 乐队 声乐 乐曲 乐章 乐谱 乐团 乐手 乐坛 交响乐 摇滚乐"),
    "都": ("du", "首都 都市 都城 都会 成都 京都 建都 帝都"),
    "还": ("huan", "归还 返还 还原 还款 偿还 还给 还击 还钱 还书 还手"),
    "调": ("tiao", "调整 调试 调节 调皮 协调 调制 调音 空调 调控 调大 调小 调低 调高"),
    "了": ("liao", "了解 了结 了不起 了望 没完没了 了如 一目了然 受不了 不了 了得 明了 了却"),
    "觉": ("jiao", "睡觉 午觉 懒觉"),
    "得": ("dei", "得去 得要 得了吧"),
    "系": ("ji", "系上 系好 系带"),
    "解": ("xie", "押解 解县"),
    "角": ("jue", "角色 主角 配角 角斗 角逐 男角 女角"),
    "便": ("pian", "便宜"),
    "藏": ("zang", "西藏 藏族 宝藏 藏文 藏语 藏区"),
    "大": ("dai", "大夫"),
    "会": ("kuai", "会计"),
    "传": ("zhuan", "传记 自传 传略 外传 正传"),
    "着": ("zhao", "着急 着火 着凉 睡着 找着 着迷"),
    "弹": ("tan", "弹出 弹窗 弹性 弹奏 弹琴 弹钢琴 反弹 弹吉他"),
    "朝": ("zhao", "朝阳 今朝 朝气 朝夕"),
    "落": ("la", "丢三落四 落下"),
    "给": ("ji", "给予 供给 补给"),
    "模": ("mu", "模样 模具 模板 模子"),
    "差": ("chai", "出差 差事"),
    "参": ("shen", "人参 海参"),
    "卡": ("ka", "卡顿 卡片 显卡 网卡 卡住 卡牌 卡比 关卡 卡带 卡包 信用卡"),
}


def pronunciation(word, common):
    result = []
    for c in word:
        key = BASE.get(c, common[c])
        if c in CONTEXT:
            alternate, patterns = CONTEXT[c]
            if any(pattern in word for pattern in patterns.split()):
                key = alternate
        result.append(key)
    return result


def generate(args):
    with zipfile.ZipFile(source("Unihan.zip", args)) as z:
        common, valid, freq = readings(z)
    entries = defaultdict(dict)

    def put(code, word, weight):
        if code:
            bucket = entries[code]
            bucket[word] = max(weight, bucket.get(word, 0))

    def phrase(syllables, word, weight):
        key = "".join(syllables)
        put(key, word, weight)
        if "ve" in key:
            put(key.replace("ve", "ue"), word, weight)
        # Abbreviated input has a separate namespace and never replaces full spelling.
        if len(word) > 1 and weight >= 300:
            put("~" + "".join(s[0] for s in syllables), word, weight)

    single = Counter()
    with tarfile.open(fileobj=source("jieba-0.42.1.tar.gz", args), mode="r:gz") as archive:
        stream = archive.extractfile("jieba-0.42.1/jieba/dict.txt")
        for line in stream:
            word, count, _ = line.decode().split()
            weight = int(count)
            if len(word) == 1:
                single[word] = weight
            elif 2 <= len(word) <= 6 and weight >= 8 and all(common.get(c) for c in word):
                phrase(pronunciation(word, common), word, weight)
    for ch, codes in valid.items():
        counts = freq[ch]
        for code in codes:
            if not code:
                continue
            if counts:
                fraction = counts[code] / sum(counts.values())
            else:
                fraction = 1 if code == common.get(ch) else 0.07
            weight = 1 + int(single[ch] * fraction) + 8 * counts[code]
            phrase([code], ch, weight)
            put("~" + code[0], ch, weight)

    # Our own chat and game vocabulary, with explicit segmentation for shortcuts.
    for i, line in enumerate((HERE / "extra.txt").read_text(encoding="utf8").splitlines()):
        if not line or line.startswith("#"):
            continue
        words = line.split()
        for word in words:
            if ":" in word:
                word, encoded = word.split(":")
                syllables = encoded.split("'")
            else:
                syllables = pronunciation(word, common)
            if len(syllables) != len(word) or not all(re.fullmatch("[a-z]+", s) for s in syllables):
                raise ValueError(f"Invalid spelling for {word}")
            phrase(syllables, word, 3_000_000 - i)

    notice = (HERE / "NOTICE.txt").read_text(encoding="utf8")
    output = HERE / "lexicon.txt"
    single_chars, words = set(), set()
    with output.open("w", encoding="utf8", newline="\n") as out:
        # Keep attribution in the linked string even when the binary travels alone.
        for line in notice.splitlines():
            out.write("# " + line + "\n" if line else "#\n")
        for key, bucket in sorted(entries.items()):
            ordered = sorted(bucket, key=lambda w: (-bucket[w], w))
            if key.startswith("~"):
                ordered = ordered[:10]
            else:
                for item in ordered:
                    (single_chars if len(item) == 1 else words).add(item)
            out.write(key + "\t" + " ".join(ordered) + "\n")
    print(f"{len(single_chars)} characters, {len(words)} words, {len(entries)} keys, {output.stat().st_size} bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=Path("target/zh-pinyin"))
    parser.add_argument("--offline", action="store_true")
    generate(parser.parse_args())
