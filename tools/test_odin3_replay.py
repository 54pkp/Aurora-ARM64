"""Offline evidence regressions; the only executed fixtures are own Python children."""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import subprocess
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
if "--include-ignored" in args:
    assert spec["suite"] == "aurora" and len(names) == 1
    assert names[0] in spec.get("synthetic_media", [])
if spec.get("force_empty"):
    names = []
print(f"\nrunning {len(names)} tests", flush=True)
counts = {"ok": 0, "FAILED": 0, "ignored": 0}
failed_names = []
for name in names:
    outcome = spec["cases"][name]
    if outcome == "ignored" and "--include-ignored" in args:
        outcome = spec.get("media_result", "ok")
    if outcome == "timeout":
        print(f"test {name} ... ", end="", flush=True)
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
        print("assertion `left == right` failed")
        print("  left: PRIVATE_FIXTURE_VALUE (https://private.invalid/?token=sensitive)")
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
        # ASCII source escapes avoid the Python 3.9 tokenizer's long UTF-8
        # physical-line issue; the child's actual case strings remain Unicode.
        script.write_text(FAKE.replace("DATA", ascii(dict(suite=name, cases=cases, **options)), 1),
                          encoding="utf-8")
        # The Windows venv launcher re-quotes and replaces argv[0] with a
        # longer path. Run the interpreter directly, like the native Rust
        # executables whose exact CreateProcess command line we are testing.
        exe = getattr(sys, "_base_executable", None) if os.name == "nt" else None
        return replay.Suite(name, folder, (exe or sys.executable, "-I", "-B", "-X", "utf8", str(script)))

    def execute(self, suites, selected, *, group_timeout=12, classify_ignored=None):
        text = io.StringIO()
        # patch.dict restores the *whole* native environment. On Windows that
        # silently deletes empty GIT_CONFIG_VALUE_n entries needed by later tests.
        key = "M28LT_SYNTHETIC_SECRET"
        if key in os.environ:
            self.addCleanup(os.environ.__setitem__, key, os.environ[key])
        else:
            self.addCleanup(os.environ.pop, key, None)
        os.environ[key] = "fake"
        with redirect_stdout(text):
            result = replay.replay(
                self.root, "1" * 40, "2" * 40, replay.Build(suites, ()), self.log,
                selected if callable(selected) else lambda *args: selected,
                classify_ignored=classify_ignored,
                jobs=2, list_timeout=12, isolate_timeout=1, group_timeout=group_timeout,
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

    def test_catalog_selection_uses_its_own_list_and_cannot_borrow_a_ui_pass(self):
        case = "tests::w91_every_catalog_entry_is_non_empty_and_balanced"
        other = "tests::translations_keep_placeholders"
        suites = {"i18n": self.suite("i18n", {case: "FAILED", other: "ignored"}),
                  "ui": self.suite("ui", {case: "ok"})}

        def selector(root, base, head, available):
            self.assertEqual(available, {"i18n": [case, other], "ui": [case]})
            return available

        result = self.execute(suites, selector)
        self.assertFalse(result["success"])
        self.assertEqual((result["selected"], result["passed"], result["failed"],
                          result["ignored"], result["not_run"]), (3, 1, 1, 1, 0))
        groups = {e["suite"]: e for e in self.events if e["event"] == "group_result"}
        self.assertEqual((groups["i18n"]["returncode"], groups["ui"]["returncode"]), (101, 0))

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

    def test_prerequisite_report_preserves_real_counts_and_selection(self):
        impact = replay.load_impact()
        suites = {"client": self.suite("client", {"cold": "ignored", "ordinary": "ok"})}

        def classify(root, head, name, selected, observed):
            self.assertEqual((root, head, name), (self.root, "2" * 40, "client"))
            self.assertEqual(set(selected), {"cold", "ordinary"})
            self.assertEqual(observed, {"cold": "ignored", "ordinary": "ok"})
            fixture = impact.IsolatedTest("src/fixture.rs", "isolated mount", "dedicated")
            return impact.IgnoredReview({"cold": fixture}, [], [], [])

        result = self.execute(suites, {"client": ["cold", "ordinary"]}, classify_ignored=classify)
        self.assertTrue(result["success"], result)
        self.assertEqual((result["selected"], result["passed"], result["ignored"]), (2, 1, 1))
        routed = [e["case"] for e in self.events if e["event"] == "requires_isolation"]
        self.assertEqual(routed, ["cold"])

    def test_known_prerequisite_cannot_hide_another_failure_or_empty_run(self):
        def classify(names, observed):
            return {"cold"}

        def inspect(status, rc, state="exited"):
            passed = int(status == "ok")
            failed = int(status == "FAILED")
            ignored = 1 + int(status == "ignored")
            lines = ["running 2 tests", "test cold ... ignored", "test sibling ... " + status,
                     f"test result: {'FAILED' if failed else 'ok'}. {passed} passed; {failed} failed; "
                     f"{ignored} ignored; 0 measured; 0 filtered out; finished in 0.01s"]
            return replay.audit(lines, ["cold", "sibling"], rc, state, classify)

        for status, rc in [("FAILED", 101), ("ignored", 0), ("ok", 1)]:
            self.assertEqual(inspect(status, rc)[0], "failed")
        self.assertEqual(inspect("ok", 0, "timeout")[0], "timeout")
        alone = ["running 1 test", "test cold ... ignored",
                 "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s"]
        self.assertEqual(replay.audit(alone, ["cold"], 0, "exited", classify)[0], "failed")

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

    def test_preexisting_sentinel_evidence_is_not_owned_and_does_not_stop_tail(self):
        area = self.log / "isolated-aurora"
        area.mkdir()
        old = area / "stdout.log"
        old.write_bytes(b"prior evidence")
        suite = self.suite("aurora", {replay.HANG_TEST: "ok", "tail::pass": "ok"})
        # The required sentinel is counted even when the impact set omits it.
        result = self.execute({"aurora": suite}, {"aurora": ["tail::pass"]})
        self.assertEqual((result["success"], result["selected"], result["passed"],
                          result["not_run"], result["failed_groups"]), (False, 2, 1, 1, 1))
        first, tail = [e for e in self.events if e["event"] == "group_result"]
        self.assertEqual((first["state"], first["stdout"], first["stderr"]), ("error", "", ""))
        self.assertEqual(tail["state"], "passed")
        self.assertEqual(old.read_bytes(), b"prior evidence")

    def test_large_non_bmp_and_quoted_selectors_run_exactly_once(self):
        # The unsplit CI-sized vector cannot be launched by CreateProcessW.
        names = [f"case::{n:04d} " + "\U0001f680" * 77 + '\\"x\\' for n in range(2229)]
        rand = "do_not_run_this_unselected_case"
        suite = self.suite("client", {**dict.fromkeys(names, "ok"), rand: "FAILED"})
        win = replay.argv_budget(suite.argv[0], {}, windows=True)
        fixed = sum(win.cost(a) for a in (*suite.argv, *replay.EXACT_ARGS))
        self.assertGreater(fixed + sum(win.cost(n) for n in names), win.capacity)
        result = self.execute({"client": suite}, {"client": names})
        self.assertTrue(result["success"], result)
        self.assertEqual((result["selected"], result["passed"], result["not_run"]), (2229, 2229, 0))
        groups = [e for e in self.events if e["event"] == "group_result"]
        self.assertGreater(len(groups), 1)
        seen = []
        for e in groups:
            raw = replay.text_log(Path(e["stdout"]))
            observed = [m[1] for line in raw if (m := replay.OUTCOME.fullmatch(line))]
            seen.extend(observed)
            self.assertEqual(len(observed), e["selected"])
            self.assertLessEqual(len(observed), replay.MAX_SHARD_CASES)
            if os.name == "nt":
                self.assertLessEqual(fixed + sum(win.cost(n) for n in observed), 32767)
            self.assertTrue((Path(e["stdout"]).parent / "home").is_dir())
            self.assertTrue((Path(e["stderr"]).parent / "tmp").is_dir())
        self.assertEqual(seen, names)
        self.assertEqual(len({e["stdout"] for e in groups}), len(groups))

    def test_shard_failure_and_ignored_do_not_block_same_suite(self):
        cases = {"first::broken": "FAILED", "first::ignored": "ignored",
                 "later::one": "ok", "later::two": "ok", "later::three": "ok"}
        with patch.object(replay, "MAX_SHARD_CASES", 2):
            result = self.execute({"client": self.suite("client", cases)}, {"client": list(cases)})
        self.assertFalse(result["success"])
        self.assertEqual((result["selected"], result["passed"], result["failed"], result["ignored"],
                          result["not_run"], result["failed_groups"]), (5, 3, 1, 1, 0, 1))
        groups = [e for e in self.events if e["event"] == "group_result"]
        self.assertEqual([e["returncode"] for e in groups], [101, 0, 0])
        first = groups[0]
        diagnostic = " ".join(first["issues"])
        self.assertIn("first::broken", diagnostic)
        self.assertIn("assertion left == right failed at synthetic_fixture.rs:12", diagnostic)
        self.assertNotIn("PRIVATE_FIXTURE", diagnostic)
        self.assertNotIn("token=", diagnostic)
        self.assertIn("PRIVATE_FIXTURE_VALUE", Path(first["stdout"]).read_text(encoding="utf-8"))
        self.assertLess(len(diagnostic), 400)

    def test_same_suite_timeout_keeps_partial_and_executes_following_shard(self):
        cases = {"first::ok": "ok", "z::stuck": "timeout", "a::never": "ok", "later::ok": "ok"}
        with patch.object(replay, "MAX_SHARD_CASES", 3):
            result = self.execute({"client": self.suite("client", cases)}, {"client": list(cases)},
                                  group_timeout=1)
        self.assertFalse(result["success"])
        self.assertEqual((result["selected"], result["passed"], result["not_run"],
                          result["timeouts"]), (4, 2, 2, 1))
        bad, good = [e for e in self.events if e["event"] == "group_result"]
        self.assertEqual((bad["state"], good["state"]), ("timeout", "passed"))
        self.assertIn("first uncompleted: z::stuck", " ".join(bad["issues"]))
        self.assertIn("slow assertion", Path(bad["stderr"]).read_text(encoding="utf-8"))

    def test_lock_timeout_is_isolated_without_swallowing_siblings(self):
        lock = "builtin::chat_image_picker::tests::same_pass_group_visit_retires_direct_review_but_keeps_local_draft"
        cases = {replay.HANG_TEST: "ok", "first": "ok", lock: "timeout", "later": "ok"}
        result = self.execute({"aurora": self.suite("aurora", cases)}, {"aurora": list(cases)})
        self.assertFalse(result["success"])
        self.assertEqual((result["selected"], result["passed"], result["timeouts"], result["not_run"]),
                         (4, 3, 1, 1))
        bad = [e for e in self.events if e["event"] == "group_result" and e["state"] == "timeout"]
        self.assertEqual([e["selected"] for e in bad], [1])
        self.assertIn(replay.display_name(lock), " ".join(bad[0]["issues"]))

    def test_only_selected_synthetic_media_receive_the_opt_in_flag(self):
        trim = "bigpicture::screens::media::tests::w09_trim_real_seek_red_then_blue_fixture"
        cut = ("bigpicture::system::recording::w35_frame_trim::"
               "non_keyframe_export_proves_actual_decoded_frames_and_retains_source")
        sibling = trim + "_private"
        cases = {replay.HANG_TEST: "ok", trim: "ignored", sibling: "ignored",
                 cut: "ignored", cut + "_private": "ignored", "after": "ok"}
        suites = {"aurora": self.suite("aurora", cases, synthetic_media=[trim, cut]),
                  "client": self.suite("client", {trim: "ignored", cut: "ignored"})}
        result = self.execute(suites, {"aurora": list(cases), "client": [trim, cut]})
        self.assertFalse(result["success"])
        self.assertEqual((result["selected"], result["passed"], result["ignored"], result["not_run"]),
                         (8, 4, 4, 0))

    def test_synthetic_media_failure_counts_even_when_ordinary_cases_pass(self):
        ring = ("bigpicture::system::recording::screencopy::tests::"
                "w52_software_ring_keeps_first_aac_priming_and_source_receipts")
        cases = {replay.HANG_TEST: "ok", ring: "ignored", "sibling": "ok"}
        suite = self.suite("aurora", cases, synthetic_media=[ring], media_result="FAILED")
        result = self.execute({"aurora": suite}, {"aurora": list(cases)})
        self.assertFalse(result["success"])
        self.assertEqual((result["passed"], result["failed"], result["ignored"], result["not_run"]),
                         (2, 1, 0, 0))

    def test_oversized_singleton_is_not_launched_or_silently_dropped(self):
        huge = "secret value?token=" + "x" * 34000
        cases = {huge: "ok", "tail::good": "ok"}
        win = replay.argv_budget("test.exe", {}, windows=True)
        with patch.object(replay, "argv_budget", return_value=win):
            result = self.execute({"client": self.suite("client", cases)}, {"client": list(cases)})
        self.assertEqual((result["success"], result["selected"], result["passed"],
                          result["not_run"], result["failed_groups"]), (False, 2, 1, 1, 1))
        bad, good = [e for e in self.events if e["event"] == "group_result"]
        self.assertEqual((bad["state"], bad["returncode"], good["state"]), ("error", None, "passed"))
        self.assertIn("safe native launch limit", str(bad["issues"]))
        self.assertIn("first uncompleted: selector#", str(bad["issues"]))
        self.assertNotIn("token=", str(bad["issues"]))
        self.assertEqual(Path(bad["stdout"]).stat().st_size, 0)

    def test_8586_plan_covers_every_selector_and_preserves_small_group(self):
        names = [f"group::{n:05}" for n in range(8586)]
        suite = replay.Suite("client", self.root, (str(self.root / "long tree" / "native.exe"),))
        big = list(replay.case_chunks(suite, names, self.log, ()))
        self.assertEqual([n for chunk in big for n in chunk], names)
        self.assertEqual(max(map(len, big)), replay.MAX_SHARD_CASES)
        self.assertEqual(list(replay.case_chunks(suite, names[:3], self.log, ())), [names[:3]])
        real = self.suite("client", dict.fromkeys(names, "ok"))
        result = self.execute({"client": real}, {"client": names})
        self.assertTrue(result["success"], result)
        self.assertEqual((result["selected"], result["passed"], result["not_run"]),
                         (8586, 8586, 0))
        self.assertEqual(sum(e["selected"] for e in self.events if e["event"] == "group_result"),
                         8586)

    def test_hero_texture_expected_panic_is_one_actual_outcome(self):
        # --list omits the annotation that libtest adds to --format pretty.
        case = ("bigpicture::steam_ui::home::hero_motion::tests::"
                "w52_hero_texture_frame_checks_later_patch_not_just_first_delta")
        pretty = case + " - should panic"
        self.assertEqual(replay.display_name(pretty), "selector#3078faa22357")
        summary = ("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
                   "0 filtered out; finished in 0.01s")
        def run(*lines, rc=0, last=summary, selected=case):
            return replay.audit(["running 1 test", *lines, last], [selected], rc, "exited")
        ok = f"test {pretty} ... ok"
        self.assertEqual(run(ok), ("passed", 1, 0, 0, 0, []))
        self.assertEqual(run(ok, selected=pretty), ("passed", 1, 0, 0, 0, []))
        self.assertEqual(run(ok, f"test {case} ... ok")[0], "failed")
        self.assertEqual(run(f"test {pretty} (wrong) ... ok")[0], "failed")
        self.assertEqual(run(f"test {pretty} - should panic ... ok")[0], "failed")
        failed = summary.replace("ok. 1 passed; 0 failed", "FAILED. 0 passed; 1 failed")
        self.assertEqual(run(f"test {pretty} ... FAILED", rc=101, last=failed)[:5],
                         ("failed", 0, 1, 0, 0))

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


class ArgvLimits(unittest.TestCase):
    def test_win32_native_quote_utf16_and_nul_boundaries(self):
        exe = "D:\\tested tree\\\U0001f680\\aurora-native.exe"
        argv = [exe, "", "simple", 'a b\\"tail', "quoted path \\\\",
                "\U0001f680" * 9, *replay.EXACT_ARGS]
        budget = replay.argv_budget(exe, {}, windows=True)
        native_line = subprocess.list2cmdline(argv)
        size = sum(budget.cost(a) for a in argv)
        self.assertEqual(size, len(native_line.encode("utf-16-le")) // 2 + 1)
        self.assertGreater(size, len(native_line) + 1)
        self.assertEqual(budget.capacity, 32767)
        fill = "x" * (budget.capacity - size - 1)
        self.assertEqual(size + budget.cost(fill), budget.capacity)
        self.assertGreater(size + budget.cost(fill + "x"), budget.capacity)

    def test_posix_native_bytes_env_pointers_and_single_string_limit(self):
        env = {"PATH": "/private path", "HOME": "/tmp/" + "\U0001f680" * 300}
        exe = "/long test path/native"
        def sysconf(key):
            return {"SC_ARG_MAX": 16384, "SC_PAGE_SIZE": 4096}[key]
        with patch.object(replay.os, "sysconf", create=True, side_effect=sysconf):
            budget = replay.argv_budget(exe, env, windows=False)
            empty = replay.argv_budget(exe, {}, windows=False)
            huge = replay.argv_budget(exe, {"VAR": "z" * 131072}, windows=False)
        pointer = struct.calcsize("P")
        expected = sum(len(os.fsencode(k + "=" + v)) + 1 + pointer for k, v in env.items())
        self.assertEqual(empty.capacity - budget.capacity, expected)
        self.assertLess(empty.capacity, 16384 - len(os.fsencode(exe)))
        arg = 'a "b"\\\U0001f680'
        self.assertEqual(budget.cost(arg), len(os.fsencode(arg)) + 1 + pointer)
        self.assertEqual(budget.cost("x" * 131072), float("inf"))
        self.assertLessEqual(huge.capacity, 0)


    def test_posix_chunks_use_real_paths_and_sanitized_child_environment(self):
        root = Path(tempfile.gettempdir()).resolve() / "hypothetical long log path"
        suite = replay.Suite("voice", root / "source", (str(root / "bin" / "native test"),))
        names = [f"case {i}:" + "\U0001f680" * 24 for i in range(400)]
        native = replay.argv_budget
        conf = {"SC_ARG_MAX": 16384, "SC_PAGE_SIZE": 4096}
        with patch.object(os, "environ", {"PATH": "x" * 6900}), \
                patch.object(replay.os, "sysconf", create=True, side_effect=conf.__getitem__), \
                patch.object(replay, "argv_budget",
                             side_effect=lambda exe, env: native(exe, env, windows=False)):
            chunks = list(replay.case_chunks(suite, names, root, ()))
            self.assertEqual([n for chunk in chunks for n in chunk], names)
            self.assertLess(max(map(len, chunks)), replay.MAX_SHARD_CASES)
            for i, chunk in enumerate(chunks, 1):
                folder = root / ("tests-voice" if i == 1 else f"tests-voice-{i:04d}")
                env = replay.child_env(suite, folder / "home", folder / "tmp", ())
                bound = native(suite.argv[0], env, windows=False)
                self.assertLessEqual(sum(bound.cost(a) for a in (*suite.argv, *chunk, *replay.EXACT_ARGS)),
                                     bound.capacity)


class ArtifactReceipts(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="m28lt-cargo-evidence-")
        self.addCleanup(self.tmp.cleanup)
        self.area = Path(self.tmp.name).resolve()

    def make(self, target, name="client"):
        root = self.area / "tested root"
        root.mkdir()
        lock = root / "Cargo.lock"
        lock.write_text("fixture", encoding="utf-8")
        folder = root / "crates" / name
        (folder / "src").mkdir(parents=True)
        manifest = folder / "Cargo.toml"
        source = folder / "src" / "lib.rs"
        manifest.touch()
        source.touch()
        target_dir = self.area / "target cache"
        out = target_dir / (replay.MSVC if target == replay.MSVC else "") / "debug" / "deps"
        out.mkdir(parents=True)
        exe = out / (name + "-1133557799aabbcc" + (".exe" if target == replay.MSVC else ""))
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
            "target": {"name": name, "test": True, "kind": ["lib"], "src_path": str(source)},
            "executable": str(exe), "filenames": [str(exe)], "features": [],
            "manifest_path": str(manifest), "package_id": "path+" + folder.as_uri() + f"#{name}@0.1.0",
        }
        messages = [artifact, {"reason": "build-finished", "success": True}]
        artifacts = self.area / "cargo.jsonl"
        receipt_path = self.area / "cargo.jsonl.receipt.json"
        receipt = dict(schema=1, head="a" * 40, target=target, target_dir=str(target_dir),
                       profile="debug", cargo_exit=0,
                       cargo_argv=["test", "--locked", "-p", name, "--lib", "--no-run",
                                   "--message-format=json-render-diagnostics"],
                       lock_sha256=replay.digest(lock), executables={name: replay.digest(exe)})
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

    def test_native_catalog_uses_the_attested_crate_library(self):
        self.make(replay.NATIVE, "i18n")
        suite = self.read().suites["i18n"]
        self.assertEqual((suite.folder, suite.argv), (self.root / "crates/i18n", (str(self.exe),)))
        self.messages[0]["target"]["kind"] = ["bin"]
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "wrong manifest/source"):
            self.read()

    def test_msvc_catalog_executable_hash_is_required(self):
        self.make(replay.MSVC, "i18n")
        self.assertEqual(set(self.read().suites), {"i18n"})
        self.exe.write_bytes(self.exe.read_bytes() + b"other build")
        with self.assertRaisesRegex(replay.ReplayError, "executable witness"):
            self.read()

    def test_old_manifest_works_but_explicit_catalog_build_cannot_omit_it(self):
        self.make(replay.NATIVE)
        self.assertEqual(set(self.read().suites), {"client"})
        self.receipt["cargo_argv"].extend(["-p", "i18n"])
        self.write()
        with self.assertRaisesRegex(replay.ReplayError, "i18n"):
            self.read()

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
