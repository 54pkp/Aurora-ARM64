"""Offline selector regressions; historical logs are selection fixtures only."""
from __future__ import annotations
import contextlib
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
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


    def test_desktop_capsule_include_owner_selects_seven_named_regressions(self):
        # Names from the historical M54V source-derived audit; this is a
        # selection fixture, not an observed runner inventory or Rust run.
        fragment = "apps/desktop/src/bigpicture/steam_ui/capsule_fallback_paint.rs"
        self.put(fragment, "fn paint_capsule() {}\n")
        self.put("apps/desktop/src/bigpicture/steam_ui/primitives.rs",
                 'include!("capsule_fallback_paint.rs");\n')
        head = self.commit()
        wanted = [
            "bigpicture::steam_ui::primitives::w53_m46q_capsule_title_ink_tests::w53_m46q_capsule_accent_and_descender_fit_after_pixel_snap",
            "bigpicture::steam_ui::primitives::w53_m46q_capsule_title_ink_tests::w53_m46q_capsule_at_home_portrait_minimum_keeps_visible_ink",
            "bigpicture::steam_ui::primitives::w53_m46q_capsule_title_ink_tests::w53_m47jg_capsule_real_han_ink_is_not_replacement_glyphs",
            "bigpicture::steam_ui::primitives::w53_m46q_capsule_title_ink_tests::w53_m46q_capsule_two_rows_keep_real_cjk_ink_inside_the_card",
            "bigpicture::steam_ui::primitives::w53_m49x_capsule_matte_tests::cropped_fractional_matte_respects_card_corner_and_keeps_one_tint_layer",
            "bigpicture::steam_ui::primitives::m53n_capsule_matte_witness_tests::obsolete_rect_probe_is_red_and_actual_matte_witness_covers_the_card",
            "bigpicture::steam_ui::primitives::m53n_capsule_matte_witness_tests::square_matte_is_real_gradient_but_cannot_pose_as_a_rounded_cover",

        ]
        prefix = "bigpicture::steam_ui::"
        negative = [prefix + "capsule_fallback_paint::tests::not_an_owner",
                    prefix + "primitives_extra::tests::not_an_owner",
                    prefix + "chrome::tests::unrelated",
                    prefix + "tests::outer_parent",
                    "unrelated::tests::paint_capsule"]
        available = {"aurora": [*negative, *wanted, *impact.HISTORICAL, wanted[0]],
                     "client": wanted, "headless": wanted,
                     "i18n": list(impact.CATALOG_TESTS)}
        got, _ = self.select(head, available)
        self.assertEqual(got["aurora"][:len(impact.HISTORICAL)], list(impact.HISTORICAL))
        self.assertEqual(set(got["aurora"][len(impact.HISTORICAL):]), set(wanted))
        self.assertEqual(len(got["aurora"]), len(impact.HISTORICAL) + len(wanted))
        self.assertEqual(got["i18n"], list(impact.CATALOG_TESTS))
        self.assertEqual(set(got), {"aurora", "i18n"})

    def test_other_literal_desktop_include_owners_are_exact(self):
        prefix = "apps/desktop/src/bigpicture/steam_ui/"
        scope = "bigpicture::steam_ui::"
        pairs = [
            ("chrome_geometry.rs", "primitives"),
            ("chrome_paint.rs", "chrome"),
            ("glyph_paint.rs", "glyphs"),
            ("home_recents_paint.rs", "home"),

        ]
        for fragment, owner in pairs:
            with self.subTest(fragment=fragment):
                self.base = self.git("rev-parse", "HEAD")
                self.put(prefix + fragment, "fn shared_paint() {}\n")
                head = self.commit()
                wanted = scope + owner + "::nested_tests::exact"
                wrong = scope + pathlib.PurePosixPath(fragment).stem + "::tests::wrong"
                got, _ = self.select(head, {"aurora": [wrong, wanted],
                                            "client": [wanted]})
                self.assertEqual(got, {"aurora": [wanted]})

    def test_include_name_in_other_directory_does_not_remap(self):
        self.put("apps/desktop/src/other/capsule_fallback_paint.rs",
                 "fn other_paint() {}\n")
        head = self.commit()
        wanted = "other::capsule_fallback_paint::tests::exact"
        wrong = "bigpicture::steam_ui::primitives::nested_tests::unrelated"
        got, _ = self.select(head, {"aurora": [wrong, wanted]})
        self.assertEqual(got, {"aurora": [wanted]})

    def test_include_owner_rename_preserves_old_and_new_scope(self):
        self.put("apps/desktop/src/bigpicture/steam_ui/chrome_geometry.rs",
                 "fn shared_geometry() {}\n")
        self.base = self.commit()
        self.git("mv", "apps/desktop/src/bigpicture/steam_ui/chrome_geometry.rs",
                 "apps/desktop/src/new_geometry.rs")
        head = self.commit()
        old = "bigpicture::steam_ui::primitives::nested_tests::old"
        new = "new_geometry::tests::new"
        wrong = "bigpicture::steam_ui::chrome_geometry::tests::wrong"
        got, _ = self.select(head, {"aurora": [wrong, old, new]})
        self.assertEqual(set(got["aurora"]), {old, new})

    def test_catalog_guards_cover_each_official_rust_scan_root(self):
        guards = [
            "tests::every_language_covers_all_strings",
            "tests::w91_every_catalog_entry_is_non_empty_and_balanced",
        ]
        # These are the official recursive scan roots, including installer
        # (which has no existing primary suite in this selector).
        for root in ("apps/desktop/src", "apps/installer/src", "crates/ui/src", "crates/video/src"):
            with self.subTest(root=root):
                self.put(root + "/nested/new_label.rs", 'fn label() { let _ = i18n::t!("New label"); }\n')
                head = self.commit()
                got, _ = self.select(head, {"i18n": [guards[0] + "_more", "other::" + guards[0],
                                                     "tests::translations_keep_placeholders", *guards, guards[0]]})
                self.assertEqual(got, {"i18n": guards})
                self.base = head  # Put only this root in the next diff.

    def test_catalog_guards_cover_independent_rust_path_without_replaying_resume(self):
        self.put("apps/desktop/src/odin_resume/input.rs", 'fn label() { let _ = t!("Wake label"); }\n')
        head = self.commit()
        guards = ["tests::every_language_covers_all_strings",
                  "tests::w91_every_catalog_entry_is_non_empty_and_balanced"]
        got, _ = self.select(head, {"i18n": guards, "aurora": [impact.RESUME_HISTORY[0]],
                                    "resume": ["input::tests::wake"]})
        self.assertEqual(got, {"i18n": guards})

    def test_catalog_guards_do_not_match_non_scan_paths_or_extensions(self):
        for path in ("crates/client/src/news.rs", "crates/ui/examples/icon_png.rs",
                     "apps/desktop/src_extra/page.rs", "apps/installer/build.rs",
                     "crates/video/src/fixture.txt"):
            self.put(path, 'const LABEL: &str = r#"t!("Not scanned")"#;\n')
        head = self.commit()
        primary = "news::tests::real"
        got, _ = self.select(head, {"client": [primary], "i18n": [
            "tests::every_language_covers_all_strings",
            "tests::w91_every_catalog_entry_is_non_empty_and_balanced",
        ]})
        self.assertEqual(got, {"client": [primary]})

    def test_catalog_guards_missing_from_list_are_not_substituted(self):
        self.put("apps/desktop/src/bigpicture/menu.rs", 'fn label() { let _ = t!("New label"); }\n')
        head = self.commit()
        primary = "bigpicture::menu::tests::current"
        coverage = "tests::every_language_covers_all_strings"
        balance = "tests::w91_every_catalog_entry_is_non_empty_and_balanced"
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(impact.ImpactError) as ctx:
            impact.select(self.root, self.base, head, {"aurora": [primary], "i18n": [coverage, balance + "_fake"]})
        self.assertEqual(ctx.exception.selected, {"aurora": [primary], "i18n": [coverage]})
        self.assertIn(balance, str(ctx.exception))
        got, notes = self.select(head, {"aurora": [primary]})
        self.assertEqual(got, {"aurora": [primary]})
        self.assertIn("catalog guards unavailable (not run)", notes)

    def test_widget_change_selects_ui_widgets_and_verified_steam_text_consumer(self):
        self.put("crates/ui/src/widgets.rs", "fn updated() {}\n")
        head = self.commit()
        widgets = "widgets::markup_tests::animation_state_repaints_and_loops_after_completion"
        steam_text = "steam_text::tests::received_sticker_synthetic_two_frame_gif_uses_the_widgets_animation_clock"
        unrelated = "calendar_tests::m29l_locale_clock_and_decimal_units_cover_all_supported_languages"
        got, _ = self.select(head, {"ui": [widgets, steam_text, unrelated, "widgets_extra::tests::lookalike"],
                                    "aurora": [widgets, steam_text]})
        self.assertEqual(got, {"ui": [widgets, steam_text]})

    def test_shared_texture_harness_selects_real_ui_regressions_not_all_ui(self):
        self.put("apps/desktop/src/test_textures.rs", "fn revised() {}\n")
        head = self.commit()
        ui_cases = [
            "test_textures::tests::m28lm_real_run_ui_atlas_generated_image_and_free",
            "widgets::markup_tests::animation_state_repaints_and_loops_after_completion",
            "steam_text::tests::w52_emoticon_slot_geometry_does_not_change_when_pixels_disappear",
        ]
        got, _ = self.select(head, {"ui": [*ui_cases, "calendar_tests::unrelated", "test_textures_shadow::test"]})
        self.assertEqual(got, {"ui": ui_cases})

    def test_catalog_file_preserves_existing_i18n_module_selection(self):
        self.put("crates/i18n/locales/zh-CN.toml", 'Hello = "Hello"\n')
        head = self.commit()
        old_case = "tests::translations_keep_placeholders"
        balance = "tests::w91_every_catalog_entry_is_non_empty_and_balanced"
        got, _ = self.select(head, {"i18n": [old_case, balance]})
        self.assertEqual(got, {"i18n": [old_case, balance]})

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

    def test_resume_real_client_and_probe_inputs_not_just_copied_spans(self):
        # test_odin3_resume.py depends on real_client::{Event, State}, whose
        # native ARM64 dependency closure includes download::lepton, the client
        # Cargo graph and its build inputs. The probe directly imports root
        # scale logic and test_textures rather than the rest of desktop UI.
        required = (
            "crates/client/src/download/lepton.rs",
            "crates/client/src/lib.rs",
            "crates/client/Cargo.toml",
            "crates/auth/src/lib.rs",
            "crates/depot/src/lib.rs",
            "crates/local/src/lib.rs",
            "crates/net/src/lib.rs",
            "crates/proto/build.rs",
            "crates/proto/protos/webui/service_familygroups.proto",
            "crates/vdf/Cargo.toml",
            "crates/voice/src/lib.rs",
            "crates/model/src/lib.rs",
            "crates/i18n/locales/zh-CN.toml",
            "apps/desktop/src/bigpicture/mod.rs",
            "apps/desktop/src/test_textures.rs",
            "vendor/epaint/Cargo.toml",
        )
        prev = self.base
        for path in required:
            with self.subTest(path=path):
                self.put(path, "fixture change\n")
                head = self.commit()
                self.assertIn("resume", impact.independent(self.root, prev, head))
                prev = head
        # Manifest/lock/config changes remain inputs of every independent suite.
        for path in ("Cargo.toml", "Cargo.lock", ".cargo/config.toml"):
            with self.subTest(path=path):
                self.put(path, "manifest fixture\n")
                head = self.commit()
                self.assertEqual(impact.independent(self.root, prev, head),
                                 ["decky", "resume", "headless"])
                prev = head

    def test_resume_dependency_deleted_or_renamed_both_directions(self):
        dep = "crates/client/src/download/lepton.rs"
        self.put(dep, "unchanged bytes\n")
        occupied = self.commit()
        self.git("rm", "--", dep)
        removed = self.commit()
        self.assertEqual(impact.independent(self.root, occupied, removed), ["resume", "headless"])
        self.put(dep, "unchanged bytes\n")
        restored = self.commit()
        # Rename away from the dependency namespace; --no-renames includes
        # the deleted source path even when destination bytes are identical.
        (self.root / "docs").mkdir(exist_ok=True)
        self.git("mv", "--", dep, "docs/lepton.rs")
        moved_out = self.commit()
        self.assertEqual(impact.independent(self.root, restored, moved_out), ["resume", "headless"])
        self.git("mv", "--", "docs/lepton.rs", dep)
        moved_in = self.commit()
        self.assertEqual(impact.independent(self.root, moved_out, moved_in), ["resume", "headless"])

    def test_resume_does_not_replay_unrelated_desktop_or_crates(self):
        for path, expected in (
            ("apps/desktop/src/bigpicture/steam_ui/content_transition.rs", ["headless"]),
            ("crates/store/src/lib.rs", ["headless"]),
            ("crates/plugins/src/lib.rs", ["decky"]),
            ("crates/clientish/src/lib.rs", []),
            ("vendor/epaintish/src/lib.rs", []),
            ("packaging/odin3/experiments/sway-1.12-odin-sdr-tear.patch", []),
            ("tools/test_odin3_game_capture.py", []),
            ("docs/resume_notes.md", []),
        ):
            with self.subTest(path=path):
                self.put(path, "unrelated change\n")
                head = self.commit()
                self.assertEqual(impact.independent(self.root, self.base, head), expected)
                self.base = head

    def test_resume_names_not_selected_via_global_prefix(self):
        self.put("Cargo.toml", "# manifest change\n")
        head = self.commit()
        got, _ = self.select(head, {"aurora": [impact.RESUME_HISTORY[0], "ordinary::test"],
                                    "resume": ["probe::test"]})
        self.assertEqual(got, {"aurora": ["ordinary::test"]})


    VIDEO = "live::tests::ffmpeg_broadcast_handles_audio_and_silent_feeds"
    VPATH = "crates/video/src/live.rs"

    def isolation_source(self, *, ignored=True, leaf=None, prefix=""):
        body = "#[test]\n" + ('#[ignore = "offline HLS"]\n' if ignored else "")
        return prefix + "mod tests {\n" + body + "fn " + (leaf or self.VIDEO.split("::")[-1]) + "() {}\n}\n"

    def anchors(self):
        self.put(self.VPATH, self.isolation_source())
        one = self.commit()
        self.put(self.VPATH, self.isolation_source(prefix="// unrelated shift\n"))
        two = self.commit()
        self.enter_patch((one, two))
        return one, two

    def enter_patch(self, revisions):
        patch = mock.patch.object(impact, "_ISOLATION_ANCHORS", revisions)
        patch.start()
        self.addCleanup(patch.stop)

    def review(self, head, selected, observed, suite="video"):
        return impact.classify_ignored(self.root, head, suite, selected, observed)

    def test_isolation_selected_unchanged_and_only_observed_known_is_not_run(self):
        _, head = self.anchors()
        unknown = self.VIDEO + "_new"
        failed, absent, ok = "live::ordinary_failure", "live::absent", "live::ordinary_ok"
        available = {"video": [self.VIDEO, unknown, failed, absent, ok]}
        selected, _ = self.select(head, available)
        self.assertEqual(selected, available)
        review = self.review(head, selected["video"],
                             {self.VIDEO: "ignored", unknown: "ignored", failed: "FAILED", ok: "ok"})
        self.assertEqual(list(review.known_unexecuted), [self.VIDEO])
        self.assertIn("--exact --ignored", review.known_unexecuted[self.VIDEO].dedicated_run)
        self.assertEqual((review.unexpected_ignored, review.failed, review.missing), ([unknown], [failed], [absent]))
        self.assertEqual(selected, available)
        for status, attr in [({}, "missing"), ({self.VIDEO: "FAILED"}, "failed")]:
            review = self.review(head, [self.VIDEO], status)
            self.assertFalse(review.known_unexecuted)
            self.assertEqual(getattr(review, attr), [self.VIDEO])
        self.assertFalse(self.review(head, [self.VIDEO], {self.VIDEO: "ok"}).known_unexecuted)

    def test_isolation_rejects_wrong_suite_rename_missing_or_ambiguous_source(self):
        _, head = self.anchors()
        self.assertEqual(self.review(head, [self.VIDEO], {self.VIDEO: "ignored"}, "client").unexpected_ignored,
                         [self.VIDEO])
        for source in [self.isolation_source(leaf="renamed"), self.isolation_source() + self.isolation_source()]:
            self.put(self.VPATH, source)
            rev = self.commit()
            self.assertEqual(self.review(rev, [self.VIDEO], {self.VIDEO: "ignored"}).unexpected_ignored,
                             [self.VIDEO])
        self.git("mv", self.VPATH, "crates/video/src/moved.rs")
        head = self.commit()
        self.assertEqual(self.review(head, [self.VIDEO], {self.VIDEO: "ignored"}).unexpected_ignored, [self.VIDEO])

    def test_isolation_does_not_grandfather_a_later_disable_or_a_reintroduced_ignore(self):
        _, old = self.anchors()
        self.put(self.VPATH, self.isolation_source(ignored=False))
        active = self.commit()
        self.assertEqual(self.review(active, [self.VIDEO], {self.VIDEO: "ignored"}).unexpected_ignored, [self.VIDEO])
        self.put(self.VPATH, self.isolation_source())
        again = self.commit()
        self.assertEqual(self.review(again, [self.VIDEO], {self.VIDEO: "ignored"}).unexpected_ignored, [self.VIDEO])
        for anchors in [(active, again), (old, active)]:
            with mock.patch.object(impact, "_ISOLATION_ANCHORS", anchors):
                self.assertEqual(self.review(again, [self.VIDEO], {self.VIDEO: "ignored"}).unexpected_ignored,
                                 [self.VIDEO])

    def test_isolation_does_not_accept_malformed_or_unselected_outcomes(self):
        _, head = self.anchors()
        for selected, outcomes in [([self.VIDEO] * 2, {}), ([self.VIDEO], {"other": "ignored"}),
                                   ([self.VIDEO], {self.VIDEO: "not_run"})]:
            with self.assertRaises(impact.ImpactError):
                self.review(head, selected, outcomes)
        with self.assertRaises(impact.ImpactError):
            self.review("0" * 40, [self.VIDEO], {self.VIDEO: "ignored"})


class ObservedExternalTests(unittest.TestCase):
    def test_only_the_three_original_live_or_machine_cases(self):
        expected = {
            ("client", "reviews::tests::live_review_feed"),
            ("local", "shortcuts::tests::real_shortcuts"),
            ("local", "compat::tests::lists_installed_tools"),
        }
        self.assertEqual(set(impact._DEVICE_OR_LIVE), expected)
        self.assertEqual(set(impact._EXTERNAL_DIGEST), expected)
        self.assertTrue(set(impact._ISOLATED).isdisjoint(expected))
        for suite, name in expected:
            note = impact._DEVICE_OR_LIVE[suite, name]
            self.assertTrue(note.prerequisite and name in note.dedicated_run)
            for observed in (None, "FAILED", "ok"):
                got = impact.classify_ignored(".", "candidate", suite, [name],
                                              {name: observed} if observed else {})
                self.assertEqual(got.known_unexecuted, {})
                self.assertEqual(got.missing, [name] if observed is None else [])
                self.assertEqual(got.failed, [name] if observed == "FAILED" else [])
            other = impact.classify_ignored(".", "candidate", "aurora", [name], {name: "ignored"})
            self.assertEqual(other.unexpected_ignored, [name])

    def test_same_marker_but_changed_body_is_not_accepted(self):
        name = "reviews::tests::live_review_feed"
        with mock.patch.object(impact, "_pair", return_value=(".", "base", "candidate")), \
                mock.patch.object(impact, "_ignore_origin", return_value=[("old", 41)]), \
                mock.patch.object(impact, "_git", return_value=(
                    b"    #[test]\n    #[ignore]\n    fn live_review_feed() {\n    }\n")):
            review = impact.classify_ignored(".", "candidate", "client", [name], {name: "ignored"})
            self.assertEqual(review.unexpected_ignored, [name])
            self.assertFalse(review.known_unexecuted)

    def test_only_the_observed_ignored_case_moves_to_the_prerequisite_list(self):
        for key, row in impact._DEVICE_OR_LIVE.items():
            suite, name = key
            names = [name, "absent", "regression", "new_ignore", "ran"]
            outcomes = {name: "ignored", "new_ignore": "ignored", "regression": "FAILED", "ran": "ok"}
            with mock.patch.object(impact, "_pair", return_value=(".", "base", "tested")), \
                    mock.patch.object(impact, "_ignore_origin", return_value=[("original", 7)]), \
                    mock.patch.object(impact, "_matches_external", return_value=True) as match:
                got = impact.classify_ignored(".", "tested", suite, names, outcomes)
            self.assertEqual(match.call_count, len(impact._ISOLATION_ANCHORS) + 1)
            self.assertEqual(got.known_unexecuted, {name: row})
            self.assertEqual(got.unexpected_ignored, ["new_ignore"])
            self.assertEqual(got.failed, ["regression"])
            self.assertEqual(got.missing, ["absent"])
            self.assertEqual(len(names), 5)
            self.assertEqual(outcomes[name], "ignored")


@unittest.skipUnless(os.environ.get("ODIN_IMPACT_SOURCE_ROOT") and os.environ.get("ODIN_IMPACT_ISOLATION_LOG"),
                     "requires local Git anchors and original ARM job 52847565375 group results")
class ActualIgnoredReview(unittest.TestCase):
    def test_windows_controller_requires_both_original_marker_and_matching_suite(self):
        root = pathlib.Path(os.environ["ODIN_IMPACT_SOURCE_ROOT"])
        case = "launch::tests::windows_drm_controller_launch"
        for sha in impact._ISOLATION_ANCHORS:
            marked = impact.classify_ignored(root, sha, "client", [case], {case: "ignored"})
            self.assertIn("Windows controller", marked.known_unexecuted[case].prerequisite)
            other = impact.classify_ignored(root, sha, "aurora", [case], {case: "ignored"})
            self.assertEqual(other.unexpected_ignored, [case])
            bad = impact.classify_ignored(root, sha, "client", [case], {case: "FAILED"})
            self.assertEqual((bad.failed, bad.known_unexecuted), ([case], {}))

    def test_original_arm_eight_names_are_retained_and_have_common_marker_ownership(self):
        root = pathlib.Path(os.environ["ODIN_IMPACT_SOURCE_ROOT"])
        log = pathlib.Path(os.environ["ODIN_IMPACT_ISOLATION_LOG"]).read_text(encoding="utf-8", errors="strict")
        # Use named group observations, never guess names from ignored totals.
        groups, results = {}, {}
        for line in log.splitlines():
            pos = line.find('{"event": "group_result"')
            if pos < 0:
                continue
            row = json.loads(line[pos:])
            suite = row["suite"]
            if suite not in ("video", "client", "aurora") or row["group"] != "tests-" + suite:
                continue
            notes = [message[len("ignored: "):] for message in row["issues"] if message.startswith("ignored: ")]
            self.assertEqual(len(notes), 1)
            names = notes[0].split(", ")
            self.assertEqual(len(set(names)), row["ignored"])
            self.assertNotIn(suite, groups)
            results[suite], groups[suite] = row, names
        self.assertEqual({s: len(ns) for s, ns in groups.items()}, {"client": 6, "aurora": 1, "video": 1})
        arm = {(s, n) for s, names in groups.items() for n in names}
        self.assertEqual(set(impact._ISOLATED), arm | {("client", "launch::tests::windows_drm_controller_launch")})
        self.assertEqual(tuple(results["video"][k] for k in ("selected", "passed", "failed", "ignored", "returncode")),
                         (77, 76, 0, 1, 0))
        a, b = impact._ISOLATION_ANCHORS
        with contextlib.redirect_stderr(io.StringIO()):
            selected = impact.select(root, a, b, groups)
        for suite, names in groups.items():
            self.assertEqual(set(selected[suite]), set(names))
            review = impact.classify_ignored(root, b, suite, names, dict.fromkeys(names, "ignored"))
            self.assertEqual(set(review.known_unexecuted), set(names))
            self.assertFalse(review.unexpected_ignored or review.missing or review.failed)
            for info in review.known_unexecuted.values():
                self.assertTrue(info.prerequisite and info.dedicated_run)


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
