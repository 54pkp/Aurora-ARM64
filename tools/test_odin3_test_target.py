"""CPU-only fixtures for both observed Cargo output layouts. Never execute binaries."""
import copy
import importlib.util
import json
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("runner", Path(__file__).with_name("odin3-test-target.py"))
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)
ROOT = Path.cwd()
HASH = "bcaedacc330055aa"


def example(name, shared=False, profile="release"):
    folder = runner.package_dir(ROOT, name)
    binary = name == "aurora"
    kind = ["bin"] if binary else ["lib"]
    if name == "steamclient":
        kind = ["cdylib", "rlib"]
    base = ROOT / "target" / profile
    path = base / "deps" if shared else base / "build" / name / HASH / "out"
    exe = str(path / (name + "-" + HASH))
    return dict(reason="compiler-artifact", profile={"test": True}, executable=exe,
                filenames=[exe], manifest_path=str(folder / "Cargo.toml"), features=[],
                package_id="path+" + folder.as_uri() + "#" + name + "@0.1.0",
                target=dict(kind=kind, name=name, test=True,
                            src_path=str(folder / ("src/main.rs" if binary else "src/lib.rs"))))


def read(rows):
    return runner.artifacts(map(json.dumps, rows), ROOT)


class TestTarget(unittest.TestCase):
    def setUp(self):
        self.items = [example(name, i % 2 == 0) for i, name in enumerate(sorted(runner.PACKAGES))]
        self.end = dict(reason="build-finished", success=True)

    def test_preserve_working_directory_arguments_and_separate_features(self):
        table = read([dict(reason="compiler-artifact", profile={"test": False}), *self.items, self.end])
        for name in runner.PACKAGES:
            suite = name if name != "steamclient" else "steamclient-default"
            selector = ["--bin", "aurora"] if name == "aurora" else ["--lib"]
            args = ["-p", name, *selector, "--", "cases::", "next_case"]
            wd, argv = runner.select(ROOT, table, suite, args)
            self.assertEqual(wd, runner.package_dir(ROOT, name))
            skips = ["--skip", runner.ISOLATED_CHILD] if name == "client" else []
            self.assertEqual(argv, [table[name], "cases::", "next_case", *skips, "--format", "pretty", "--color", "never", "--test-threads", "1"])
        for suite in ("steamclient", "steamclient-standalone", "other", "store"):
            with self.assertRaises(ValueError):
                runner.select(ROOT, table, suite, ["-p", "steamclient", "--lib", "--", "same"])
        for args in ([], ["--ignored"], ["--skip", "one"]):
            with self.assertRaises(ValueError):
                runner.select(ROOT, table, "client", ["-p", "client", "--lib", "--", *args])

    def test_bad_build_or_missing_duplicate_or_foreign_test(self):
        for rows in [self.items, self.items[1:] + [self.end], [*self.items, *self.items, self.end],
                     [*self.items, self.end, self.end], [*self.items, dict(self.end, success=False)]]:
            with self.assertRaises(ValueError):
                read(rows)
        for bad in ({"features": ["odin-standalone"]}, {"package_id": "other"},
                    {"manifest_path": "unrelated"}, {"filenames": []}):
            rows = copy.deepcopy(self.items)
            rows[0].update(bad)
            with self.assertRaises(ValueError):
                read([*rows, self.end])

    def test_chat_roster_fixture_is_client_debug_test_only(self):
        rows = [example(name, profile="debug") for name in sorted(runner.PACKAGES)]
        client = next(row for row in rows if row["target"]["name"] == "client")
        client["features"] = ["desktop-chat-roster-test"]
        table = runner.artifacts(map(json.dumps, [*rows, self.end]), ROOT, "debug")
        self.assertIn("client", table)
        foreign = next(row for row in rows if row["target"]["name"] == "aurora")
        foreign["features"] = ["desktop-chat-roster-test"]
        with self.assertRaises(ValueError):
            runner.artifacts(map(json.dumps, [*rows, self.end]), ROOT, "debug")
        release = copy.deepcopy(self.items)
        next(row for row in release if row["target"]["name"] == "client")["features"] = ["desktop-chat-roster-test"]
        with self.assertRaises(ValueError):
            read([*release, self.end])

    def test_unit_hash_and_location_match(self):
        item = example("client")
        path = Path(item["executable"])
        for bad in (path.with_name("client-" + "0" * 16), path.with_name("other-" + HASH),
                    ROOT / "elsewhere" / path.name, path.parent / ".." / path.name):
            self.assertFalse(runner.output_path(ROOT, "client", str(bad)))


if __name__ == "__main__":
    unittest.main()
