"""Fetch the two digest-checked outputs for a single Linux ARM64 push."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
import tempfile
import zipfile

NAMES = {"Aurora-Linux-aarch64": "Aurora-Linux-aarch64.tar.gz",
         "Odin3-Decky-Host-Check": "odin3-host-check.tar.gz"}
MIB = 1024 * 1024


def check(value, reason):
    if not value:
        raise ValueError(reason)


def select(repo, revision, run_id, record, listing):
    check(record["id"] == run_id and record["head_sha"] == revision
          and record["head_repository"]["full_name"] == repo
          and record["path"] == ".github/workflows/linux-arm64.yml"
          and record["event"] == "push" and record["head_branch"] == "codex/linux-arm64"
          and record["status"] == "completed" and record["conclusion"] == "success",
          "expected a successful Linux ARM64 push for this revision")
    check(listing["total_count"] == len(listing["artifacts"]), "incomplete artifact listing")
    chosen = {}
    for entry in listing["artifacts"]:
        name = entry["name"]
        if name not in NAMES:
            continue
        origin = entry["workflow_run"]
        check(name not in chosen and entry["expired"] is False and origin["id"] == run_id
              and origin["head_sha"] == revision and type(entry["id"]) is int and entry["id"] > 0
              and 0 < entry["size_in_bytes"] <= 512 * MIB
              and re.fullmatch(r"sha256:[0-9a-f]{64}", entry["digest"]), "unexpected artifact metadata")
        chosen[name] = entry
    check(chosen.keys() == NAMES.keys() and len({a["id"] for a in chosen.values()}) == 2,
          "missing or duplicate ARM64 artifact")
    return chosen


def save(directory, entry, data):
    check(len(data) == entry["size_in_bytes"] and
          entry["digest"] == "sha256:" + hashlib.sha256(data).hexdigest(), "artifact digest mismatch")
    name = NAMES[entry["name"]]
    expected = {name: 512 * MIB, name + ".sha256": 512}
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        check(len(archive.infolist()) == len(expected), "unexpected number of ZIP members")
        for item in archive.infolist():
            limit = expected.pop(item.orig_filename, 0)
            check(0 < item.file_size <= limit and item.filename == item.orig_filename
                  and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG),
                  "unexpected ZIP member")
            with archive.open(item) as src, (directory / item.filename).open("xb") as dst:
                for chunk in iter(lambda: src.read(65536), b""):
                    dst.write(chunk)
                check(dst.tell() == item.file_size, "truncated artifact")
    return directory / name


def main():
    repo, revision, build = (os.environ[k] for k in ("GITHUB_REPOSITORY", "GITHUB_SHA", "BUILD"))
    check(re.fullmatch("[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo)
          and re.fullmatch("[0-9a-f]{40}", revision) and re.fullmatch("[1-9][0-9]{6,15}", build),
          "invalid run selection")
    def api(path):
        return subprocess.check_output(["gh", "api", f"repos/{repo}/actions/{path}"], timeout=120)
    source = "runs/" + build
    records = select(repo, revision, int(build), json.loads(api(source)), json.loads(api(source + "/artifacts")))
    base = Path(os.environ["RUNNER_TEMP"])
    reuse = runpy.run_path(str(Path(__file__).with_name("reuse.py")))
    with tempfile.TemporaryDirectory(dir=base) as work:
        files = [save(Path(work), records[name], api(f"artifacts/{records[name]['id']}/zip")) for name in NAMES]
        digest = reuse["prepare"](*files, base / "decky-reuse")
    print(json.dumps(dict(build=build, revision=revision, host_js_sha256=digest)))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError, zipfile.BadZipFile):
        sys.exit("Cannot verify matching ARM64 artifacts. Choose a successful push for this commit.")
