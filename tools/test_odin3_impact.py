"""Offline selector regressions; historical logs are selection fixtures only."""
from __future__ import annotations
import contextlib
import io
import os
import pathlib
import re
import subprocess
import tempfile
import unittest

import odin3_impact as impact


class ImpactTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="odin-impact-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Synthetic selector fixture")
        self.git("config", "user.email", "selector@example.invalid")
        self.put("README.md", "fixture\n")
        self.base = self.commit()

    def git(self, *args):
        return subprocess.run(["git", "-C", str(self.root), *args], check=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout.decode().strip()

    def put(self, path, text):
        dst = self.root / path
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_text(text, encoding="utf-8")

    def commit(self):
        self.git("add", ".")
        self.git("-c", "core.hooksPath=" + str(self.root / "no-hooks"), "-c", "commit.gpgSign=false", "commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def select(self, head, available):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            result = impact.select(self.root, self.base, head, available)
        return result, err.getvalue()

    def test_exact_history_first_dedup_and_resume_independent(self):
        self.put("apps/desktop/src/bigpicture/menu.rs", "#[test]\nfn fresh_case() {}\n")
        self.put("apps/desktop/src/odin_resume/input.rs", "#[test]\nfn wake_case() {}\n")
        head = self.commit()
        history = impact.HISTORICAL[1]
        a = "bigpicture::menu::tests::fresh_case"
        available = {"aurora": [a, a, "odin_resume::input::tests::wake_case",
                               history, impact.PADDLE, impact.PADDLE + "_suffix"]}
        result, notes = self.select(head, available)
        self.assertEqual(result["aurora"][:2], [impact.PADDLE, history])
        self.assertEqual(result["aurora"].count(a), 1)
        self.assertNotIn("odin_resume::input::tests::wake_case", result["aurora"])
        self.assertNotIn(impact.PADDLE + "_suffix", result["aurora"])
        self.assertIn("historical desktop cases unavailable", notes)
        self.assertEqual(impact.independent(self.root, self.base, head), ["resume", "headless"])

    def test_module_boundary_and_wrong_suite_are_not_fuzzy(self):
        self.put("crates/client/src/custom.rs", "fn changed_api() {}\n")
        head = self.commit()
        wanted = "custom::tests::exact"
        got, _ = self.select(head, {"client": ["custom_extra::tests::exact", wanted],
                                    "voice": [wanted]})
        self.assertEqual(got, {"client": [wanted]})

    def test_changed_parent_and_cross_boundary(self):
        self.put("apps/desktop/src/bigpicture/screens/controller_layout/action_set_editor.rs",
                 "fn revised() {}\n")
        head = self.commit()
        a = "bigpicture::screens::controller_layout::tests::revised"
        c = "input_config::action_set_editor::tests::rebuild"
        got, _ = self.select(head, {"aurora": [a, "unrelated::revised"], "client": [c]})
        self.assertEqual(got, {"aurora": [a], "client": [c]})

    def test_container_change_does_not_expand_to_every_child(self):
        self.put("apps/desktop/src/bigpicture/mod.rs", "#[test]\nfn local_case() {}\n")
        head = self.commit()
        name = "bigpicture::tests::local_case"
        other = "bigpicture::untouched::tests::local_case"
        got, _ = self.select(head, {"aurora": [other, name]})
        self.assertEqual(got, {"aurora": [name]})

    def test_rename_matches_old_and_new_names(self):
        self.put("crates/client/src/from.rs", "fn x() {}\n")
        first = self.commit()
        self.git("mv", "crates/client/src/from.rs", "crates/client/src/to.rs")
        head = self.commit()
        with contextlib.redirect_stderr(io.StringIO()):
            got = impact.select(self.root, first, head,
                                {"client": ["from::tests::old", "to::tests::new"]})
        self.assertEqual(got, {"client": ["from::tests::old", "to::tests::new"]})

    def test_no_match_partial_history_is_failure_not_green(self):
        self.put("crates/client/src/unclassified.rs", "fn x() {}\n")
        head = self.commit()
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(impact.ImpactError) as ctx:
            impact.select(self.root, self.base, head, {"aurora": [impact.PADDLE]})
        self.assertEqual(ctx.exception.selected, {"aurora": [impact.PADDLE]})
        self.assertIn("crates/client/src/unclassified.rs", err.getvalue())

    def test_partial_unmatched_path_diagnostic(self):
        self.put("crates/client/src/custom.rs", "fn x() {}\n")
        self.put("crates/voice/src/absent.rs", "fn y() {}\n")
        head = self.commit()
        got, notes = self.select(head, {"client": ["custom::tests::x"]})
        self.assertEqual(got, {"client": ["custom::tests::x"]})
        self.assertIn("crates/voice/src/absent.rs", notes)

    def test_empty_inventory_fails_even_if_no_diff(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(impact.ImpactError):
            impact.select(self.root, self.base, self.base, {"aurora": []})

    def test_invalid_root_revision_and_list_fail_closed(self):
        with self.assertRaises(impact.ImpactError):
            impact.independent(self.root, "HEAD", self.base)
        with self.assertRaises(impact.ImpactError):
            impact.independent(self.root, "0" * 40, self.base)
        child = self.root / "sub"
        child.mkdir()
        with self.assertRaises(impact.ImpactError):
            impact.independent(child, self.base, self.base)
        with self.assertRaises(impact.ImpactError):
            impact.select(self.root, self.base, self.base, {"aurora": ["thing: test"]})

    def test_independent_uses_real_dependency_paths(self):
        self.put("tools/odin3-decky-host-check/build.rs", "fn main() {}\n")
        decky = self.commit()
        self.assertEqual(impact.independent(self.root, self.base, decky), ["decky"])
        self.put("apps/desktop/src/odin_resume/input.rs", "fn sample() {}\n")
        resume = self.commit()
        self.assertEqual(impact.independent(self.root, decky, resume), ["resume"])
        self.put("apps/desktop/src/bigpicture/steam_ui/chrome.rs", "fn chrome() {}\n")
        headless = self.commit()
        self.assertEqual(impact.independent(self.root, resume, headless), ["headless"])
        self.put("Cargo.lock", "version = 3\n")
        global_head = self.commit()
        self.assertEqual(impact.independent(self.root, headless, global_head), ["decky", "resume", "headless"])
        self.put("docs/notes.md", "docs only\n")
        docs = self.commit()
        self.assertEqual(impact.independent(self.root, global_head, docs), [])

    def test_resume_names_not_selected_via_global_prefix(self):
        self.put("Cargo.toml", "# manifest change\n")
        head = self.commit()
        got, _ = self.select(head, {"aurora": [impact.RESUME_HISTORY[0], "ordinary::test"],
                                    "resume": ["probe::test"]})
        self.assertEqual(got, {"aurora": ["ordinary::test"]})


@unittest.skipUnless(os.environ.get("ODIN_IMPACT_SOURCE_ROOT") and os.environ.get("ODIN_IMPACT_HISTORY_LOG"),
                     "requires local original M28LC source Git objects and observed ARM output")
class ActualRevisionSelection(unittest.TestCase):
    def test_real_m28lc_diff_with_observed_historical_names(self):
        root = pathlib.Path(os.environ["ODIN_IMPACT_SOURCE_ROOT"])
        log = pathlib.Path(os.environ["ODIN_IMPACT_HISTORY_LOG"]).read_text(encoding="utf-8", errors="replace")
        # Names below are actually seen in the prior ARM execution output.
        # This is an offline selection fixture, NOT today's complete --list and
        # NOT a test execution/result from the Rust candidate.
        names = list(dict.fromkeys(re.findall(r"\btest (bigpicture::[A-Za-z0-9_:]+) \.\.\.", log)))
        self.assertTrue(all(name in names for name in impact.HISTORICAL))
        self.assertIn("runner_rc=124", log)
        base = "47821c90747e7374fcc4c0b95bf859b07e706fb9"
        head = "ef472e3f438f76f20d07242327e04bf948837912"
        self.assertNotEqual(subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"]).decode().strip(), head)
        with contextlib.redirect_stderr(io.StringIO()):
            got = impact.select(root, base, head, {"aurora": names})
        self.assertEqual(got["aurora"][:len(impact.HISTORICAL)], list(impact.HISTORICAL))
        self.assertGreater(len(got["aurora"]), len(impact.HISTORICAL))
        self.assertEqual(set(got["aurora"]) - set(names), set())
        self.assertEqual(len(got["aurora"]), len(set(got["aurora"])))
        self.assertEqual(impact.independent(root, base, head), ["decky", "resume", "headless"])
        print("actual M28LC historical selection fixture: " + str(len(names)) +
              " observed desktop names, " + str(len(got["aurora"])) + " exact selected; no Rust tests executed")


if __name__ == "__main__":
    unittest.main(verbosity=2)
