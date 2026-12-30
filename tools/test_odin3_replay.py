"""Offline evidence regressions; the only executed fixtures are own Python children."""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import odin3_replay as replay


FAKE = r"""
import os
import sys
import time

spec = DATA
args = sys.argv[1:]
assert "M28LT_SYNTHETIC_SECRET" not in os.environ
assert os.environ["HOME"].endswith("home")
assert os.environ["CARGO_PKG_NAME"] == spec["suite"]
assert os.path.normcase(os.getcwd()) == os.path.normcase(os.environ["CARGO_MANIFEST_DIR"])
assert "--format" in args and "--color" in args
if "--list" in args:
    for name in spec["cases"]:
        print(f"{name}: test")
    print(f"\n{len(spec['cases'])} tests, 0 benchmarks")
    if spec.get("bad_list"):
        sys.exit(9)
    sys.exit(0)
assert "--exact" in args and "--test-threads" in args
names = args[:args.index("--exact")]
if spec.get("force_empty"):
    names = []
print(f"\nrunning {len(names)} tests", flush=True)
counts = {"ok": 0, "FAILED": 0, "ignored": 0}
failed_names = []
for name in names:
    outcome = spec["cases"][name]
    if outcome == "timeout":
        print("owned synthetic child entered slow assertion", file=sys.stderr, flush=True)
        time.sleep(30)
    else:
        line = outcome if outcome != "ignored" else "ignored, synthetic reason"
        print(f"test {name} ... {line}", flush=True)
        counts[outcome] += 1
        if outcome == "FAILED":
            failed_names.append(name)
if failed_names:
    print("failures:")
    for name in failed_names:
        print(f"---- {name} stdout ----\nassertion at synthetic_fixture.rs:12")
status = "FAILED" if counts["FAILED"] else "ok"
print("test result: {}. {} passed; {} failed; {} ignored; 0 measured; 0 filtered out; finished in 0.01s".format(
    status, counts["ok"], counts["FAILED"], counts["ignored"]))
sys.exit(101 if failed_names else 0)
"""


class Fixtures(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="m28lt-offline-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.log = self.root / "logs"
        self.log.mkdir()

    def suite(self, name, cases, **options):
        folder = self.root / name
        folder.mkdir()
        script = folder / "child.py"
        script.write_text(FAKE.replace("DATA", repr(dict(suite=name, cases=cases, **options)), 1),
                          encoding="utf-8")
        return replay.Suite(name, folder, (sys.executable, "-I", "-B", str(script)))

    def execute(self, suites, selected):
        text = io.StringIO()
        with redirect_stdout(text), patch.dict(os.environ, {"M28LT_SYNTHETIC_SECRET": "fake"}):
            result = replay.replay(
                self.root, "1" * 40, "2" * 40, replay.Build(suites, ()), self.log,
                selected if callable(selected) else lambda *args: selected,
                jobs=2, list_timeout=12, isolate_timeout=1, group_timeout=12,
            )
        self.events = [json.loads(line) for line in text.getvalue().splitlines()]
        return result

    def test_real_list_exact_and_isolation_first(self):
        suites = {
            "aurora": self.suite("aurora", {replay.HANG_TEST: "ok", "focus::one": "ok",
                                          "focus::two": "ok", "focus::unrelated": "FAILED"}),
            "client": self.suite("client", {"handoff::one": "ok", replay.ISOLATED_CHILD: "FAILED"}),
        }
        def selector(root, base, head, available):
            self.assertEqual((root, base, head), (self.root, "1" * 40, "2" * 40))
            self.assertNotIn(replay.ISOLATED_CHILD, available["client"])
            return {"aurora": [replay.HANG_TEST, "focus::one", "focus::two"],
                    "client": ["handoff::one"]}
        result = self.execute(suites, selector)
        self.assertTrue(result["success"], self.events)
        self.assertEqual((result["passed"], result["failed"], result["groups"]), (4, 0, 3))
        starts = [x["group"] for x in self.events if x["event"] == "group_started"]
        self.assertEqual(starts[0], "isolated-aurora")

    def test_owned_timeout_and_nonzero_keep_sibling_and_assertions(self):
        suites = {
            "aurora": self.suite("aurora", {replay.HANG_TEST: "timeout", "later::fault": "FAILED"}),
            "client": self.suite("client", {"other::ok": "ok"}),
        }
        result = self.execute(suites, {"aurora": [replay.HANG_TEST, "later::fault"],
                                       "client": ["other::ok"]})
        groups = {x["group"]: x for x in self.events if x["event"] == "group_result"}
        self.assertFalse(result["success"])
        self.assertEqual((result["timeouts"], result["passed"], result["failed"], result["not_run"]),
                         (1, 1, 1, 1), self.events)
        self.assertEqual(groups["tests-aurora"]["returncode"], 101)
        self.assertIn("assertion at synthetic_fixture.rs:12",
                      Path(groups["tests-aurora"]["stdout"]).read_text())
        self.assertEqual(groups["isolated-aurora"]["state"], "timeout")

    def test_missing_duplicate_ignored_not_green(self):
        suites = {"client": self.suite("client", {"one": "ignored", "other": "ok"})}
        result = self.execute(suites, {"client": ["one", "one", "absent", "other"]})
        self.assertFalse(result["success"])
        self.assertEqual((result["passed"], result["ignored"], result["not_run"]), (1, 1, 1))
        self.assertTrue(any("duplicate" in s for s in result["problems"]))
        self.assertTrue(any("absent" in s for s in result["problems"]))

    def test_zero_match_child_cannot_report_success(self):
        suites = {"client": self.suite("client", {"one": "ok"}, force_empty=True)}
        result = self.execute(suites, {"client": ["one"]})
        self.assertFalse(result["success"])
        self.assertEqual((result["passed"], result["not_run"], result["failed_groups"]), (0, 1, 1))

    def test_list_failure_and_partial_selector_do_not_stop_other_suite(self):
        suites = {"client": self.suite("client", {"one": "ok"}, bad_list=True),
                  "voice": self.suite("voice", {"other": "ok"})}
        def selector(root, base, head, available):
            self.assertNotIn("client", available)
            issue = replay.ReplayError("client impact could not be covered")
            issue.selected = {"voice": ["other"]}
            raise issue
        result = self.execute(suites, selector)
        self.assertFalse(result["success"])
        self.assertEqual(result["passed"], 1)
        self.assertTrue(any(x["event"] == "discovery_failed" and x["rc"] == 9 for x in self.events))

    def test_list_and_outcome_corruption_fail_closed(self):
        for lines in (["x: test", "x: test", "2 tests, 0 benchmarks"],
                      ["x: test", "2 tests, 0 benchmarks"],
                      ["0 tests, 0 benchmarks"]):
            with self.assertRaises(replay.ReplayError):
                replay.parse_list(lines)
        lines = ["running 2 tests", "test x ... ok", "test x ... ok",
                 "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"]
        state, passed, _, _, missing, _ = replay.audit(lines, ["x", "y"], 0, "exited")
        self.assertEqual((state, passed, missing), ("failed", 1, 1))


class ArtifactReceipts(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="m28lt-cargo-evidence-")
        self.addCleanup(self.tmp.cleanup)
        self.area = Path(self.tmp.name).resolve()

    def make(self, target):
        root = self.area / "tested root"
        root.mkdir()
        lock = root / "Cargo.lock"
        lock.write_text("fixture", encoding="utf-8")
        folder = root / "crates" / "client"
        (folder / "src").mkdir(parents=True)
        manifest = folder / "Cargo.toml"
        source = folder / "src" / "lib.rs"
        manifest.touch()
        source.touch()
        target_dir = self.area / "target cache"
        out = target_dir / (replay.MSVC if target == replay.MSVC else "") / "debug" / "deps"
        out.mkdir(parents=True)
        exe = out / ("client-1133557799aabbcc" + (".exe" if target == replay.MSVC else ""))
        if target == replay.MSVC:
            magic = bytearray(96)
            magic[:2] = b"MZ"
            struct.pack_into("<I", magic, 60, 64)
            magic[64:70] = b"PE\x00\x00\x64\x86"
            magic[88:90] = b"\x0b\x02"
        else:
            magic = bytearray(64)
            magic[:7] = b"\x7fELF\x02\x01\x01"
            struct.pack_into("<HH", magic, 16, 3, 183)
        exe.write_bytes(magic)
        if os.name != "nt":
            exe.chmod(0o700)
        artifact = {
            "reason": "compiler-artifact", "profile": {"test": True},
            "target": {"name": "client", "test": True, "kind": ["lib"], "src_path": str(source)},
            "executable": str(exe), "filenames": [str(exe)], "features": [],
            "manifest_path": str(manifest), "package_id": "path+" + folder.as_uri() + "#client@0.1.0",
        }
        messages = [artifact, {"reason": "build-finished", "success": True}]
        artifacts = self.area / "cargo.jsonl"
        receipt_path = self.area / "cargo.jsonl.receipt.json"
        receipt = dict(schema=1, head="a" * 40, target=target, target_dir=str(target_dir),
                       profile="debug", cargo_exit=0,
                       cargo_argv=["test", "--locked", "-p", "client", "--lib", "--no-run",
                                   "--message-format=json-render-diagnostics"],
                       lock_sha256=replay.digest(lock), executables={"client": replay.digest(exe)})
        if target == replay.MSVC:
            receipt["cargo_argv"] += ["--target", target]
        self.root, self.artifacts, self.receipt_path = root, artifacts, receipt_path
        self.messages, self.receipt, self.exe = messages, receipt, exe
        self.write()

    def write(self):
        raw = "".join(json.dumps(row) + "\n" for row in self.messages).encode()
        self.artifacts.write_bytes(raw)
        self.receipt["artifacts_sha256"] = hashlib.sha256(raw).hexdigest()
        self.receipt_path.write_text(json.dumps(self.receipt), encoding="utf-8")

    def read(self, head="a" * 40):
        return replay.read_build(self.root, head, self.artifacts, self.receipt_path, self.receipt["target"])

    def test_native_manifest_and_receipt_bind_to_source(self):
        self.make(replay.NATIVE)
        self.assertEqual(set(self.read().suites), {"client"})
        with self.assertRaisesRegex(replay.ReplayError, "wrong-source"):
            self.read("b" * 40)
        (self.root / "Cargo.lock").write_text("different", encoding="utf-8")
        with self.assertRaisesRegex(replay.ReplayError, "dependency lock"):
            self.read()

    def test_msvc_explicit_target_and_executable_hash(self):
        self.make(replay.MSVC)
        self.assertEqual(set(self.read().suites), {"client"})
        self.exe.write_bytes(self.exe.read_bytes() + b"changed")
        with self.assertRaisesRegex(replay.ReplayError, "executable witness"):
            self.read()
        self.receipt["executables"]["client"] = replay.digest(self.exe)
        del self.receipt["cargo_argv"][-2:]
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "Cargo command"):
            self.read()

    def test_missing_build_and_duplicate_unit_and_jsonl_corruption(self):
        self.make(replay.NATIVE)
        self.messages[-1]["success"] = False
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "build failed"):
            self.read()
        self.messages[-1]["success"] = True
        self.messages.insert(0, self.messages[0])
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "duplicate"):
            self.read()
        with self.artifacts.open("ab") as stream:
            stream.write(b"unattested")
        with self.assertRaisesRegex(replay.ReplayError, "JSONL changed"):
            self.read()

    def test_msvc_desktop_feature_required_and_wrong_machine_rejected(self):
        self.make(replay.MSVC)
        with self.assertRaisesRegex(replay.ReplayError, "windows-test-profile"):
            replay.build_options(self.receipt, replay.MSVC, {"aurora"})
        self.receipt["cargo_argv"] += ["--features", "client/windows-test-profile"]
        replay.build_options(self.receipt, replay.MSVC, {"aurora"})
        blob = bytearray(self.exe.read_bytes())
        blob[68:70] = b"\x64\xaa"
        self.exe.write_bytes(blob)
        self.receipt["executables"]["client"] = replay.digest(self.exe)
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "native test executable"):
            self.read()


if __name__ == "__main__":
    unittest.main()
