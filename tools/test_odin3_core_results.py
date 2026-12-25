"""Only synthetic libtest streams. Run with python3 -I -B."""
import contextlib
import importlib.util
import io
from pathlib import Path
import re
import unittest

spec = importlib.util.spec_from_file_location("gate", Path(__file__).with_name("odin3-core-results.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


def fixture(names, ignored=()):
    names = list(names)
    count = len(names) + len(ignored)
    rows = [f"running {count} test" + ("s" if count != 1 else "")]
    rows.extend(f"test {n} ... ok" for n in names)
    rows.extend(f"test {n} ... ignored, private-marker" for n in ignored)
    rows.append(f"\ntest result: ok. {len(names)} passed; 0 failed; {len(ignored)} ignored; "
                "0 measured; 107 filtered out; finished in 0.02s\n")
    return ("\n" + "\n".join(rows) + "\n").encode()


class Results(unittest.TestCase):
    def check(self, suite, data, expected):
        stream = io.BytesIO(data)
        output = io.StringIO()
        with contextlib.redirect_stderr(output), contextlib.redirect_stdout(output):
            self.assertEqual(gate.main([suite], stream), expected)
        self.assertNotIn("private-marker", output.getvalue())
        if expected != 2:
            self.assertEqual(stream.tell(), len(data))
        return output.getvalue()

    def test_all_suites_and_unrelated_tests(self):
        for suite, required in gate.REQUIRED.items():
            self.check(suite, fixture(required), 0)
            extra = fixture(["extra", *reversed(required)], ["ignored_other"])
            self.check(suite, extra.replace(b"\n", b"\r\n"), 0)

    def test_should_panic_row_is_accepted(self):
        required = gate.REQUIRED["aurora"]
        rows = [f"running {len(required) + 1} tests"]
        rows.extend(f"test {n} ... ok" for n in required)
        rows.append("test odin_resume::transition_tests::rejects_bad_addr - should panic ... ok")
        rows.append(
            f"\ntest result: ok. {len(required) + 1} passed; 0 failed; 0 ignored; "
            "0 measured; 10 filtered out; finished in 0.02s\n"
        )
        self.check("aurora", ("\n" + "\n".join(rows) + "\n").encode(), 0)

    def test_drop_each_required_even_when_count_unchanged(self):
        for suite, required in gate.REQUIRED.items():
            for name in required:
                others = [x for x in required if x != name]
                self.assertIn(name, self.check(suite, fixture(others + [name + "_other"]), 1))
                self.assertIn(name, self.check(suite, fixture(others, [name]), 1))

    def test_tb0_five_artwork_boundaries_and_account_cases_stay_required(self):
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        # Read the literal selectors used by the ARM64 job, not an invented
        # filter list. odin3-test-target.py passes these as libtest substrings.
        workflow = re.sub(r"\\\n[ \t]*", " ", workflow)
        client = re.search(r"(?m)^[ \t]+core_filters=\(([^)\n]+)\)[ \t]*$", workflow)
        desktop = re.search(r"(?m)^[ \t]+checked aurora -p aurora --bin aurora -- ([^\n]+)$", workflow)
        self.assertIsNotNone(client)
        self.assertIsNotNone(desktop)
        self.assertIn('for pkg in local client depot; do', workflow)
        self.assertTrue('checked "$pkg" -p "$pkg" --lib -- "${core_filters[@]}"' in workflow,
                        "client no longer uses the core selectors")
        filters = {"client": client[1].split(), "aurora": desktop[1].split()}

        cases = {
            # Localized cache and account-owned grid; Library/Home paint gates.
            ("aurora", "bigpicture::steam_ui::library::gap15::tests"): (
                "local_portrait_requires_portrait_art_for_the_same_app",
                "portrait_prefers_owner_then_exact_and_localized_disk_cache",
                "localized_header_cache_uses_exact_and_hashed_paths_before_english",
            ),
            ("aurora", "bigpicture::steam_ui::library::tests"): (
                "library_portrait_never_uses_cached_or_remote_header",
            ),
            ("aurora", "bigpicture::steam_ui::home::tests"): (
                "tb0_home_portrait_painter_uses_current_owner_without_wide_fallback",
            ),
            # Active language, image/image2x slot, and pregenerated fallback.
            ("client", "pics::tests"): (
                "artwork_language_changes_reuse_catalog_without_cross_locale_cache_keys",
                "artwork_image2x_stays_with_its_locale_and_slot",
                "artwork_raster_variants_preserve_locale_slot_and_migrate_the_old_projection",
                "legacy_art_without_language_uses_the_default",
            ),
            ("aurora", "image_cache::tests"): (
                "localized_art_waits_for_preferred_then_falls_back_using_real_url_keys",
                "localized_art_preserves_cache_only_and_rejects_unscoped_fallbacks",
                "localized_art_portrait_candidates_skip_wrong_shape_before_pregenerated_fallback",
            ),
            ("aurora", "bigpicture::screens"): (
                "recent_home_history_requires_the_active_owner_and_respects_hidden_apps",
                "social_presence_does_not_use_hidden_or_reconnecting_personas",
            ),
            ("aurora", "bigpicture::steam_ui::detail::tests"): (
                "cached_detail_achievement_art_matches_game_lock_and_visibility",
                "cached_detail_avatar_replaces_only_its_own_valid_hash",
                "detail_category_badges_only_include_known_present_metadata",
            ),
        }
        sources = {"client": "crates/client/src", "aurora": "apps/desktop/src"}
        # `library.rs` mounts gap15 with #[path = "gap15.rs"], so its source
        # lives one directory above the module path implied by its test names.
        path_overrides = {
            "bigpicture::steam_ui::library::gap15::tests": "bigpicture/steam_ui/gap15.rs",
        }
        for (suite, module), names in cases.items():
            path = path_overrides.get(
                module, module.removesuffix("::tests").replace("::", "/") + ".rs")
            source = (root / sources[suite] / path).read_text(encoding="utf-8")
            for name in names:
                exact = f"{module}::{name}"
                with self.subTest(suite=suite, exact=exact):
                    self.assertEqual(gate.REQUIRED[suite].count(exact), 1)
                    self.assertTrue(any(selector in exact for selector in filters[suite]))
                    self.assertRegex(source, rf"#\[test\]\s+fn\s+{re.escape(name)}\s*\(")

    def test_all_required_names_are_reachable_by_arm64_selectors(self):
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        workflow = re.sub(r"\\\n[ \t]*", " ", workflow)
        rows = re.findall(r"(?m)^[ \t]+checked ([\w-]+) [^\n]+? -- ([^\n]+)$", workflow)
        self.assertEqual(len(rows), len(dict(rows)))
        selectors = {suite: flags.split() for suite, flags in rows}
        core = re.search(r"(?m)^[ \t]+core_filters=\(([^)\n]+)\)[ \t]*$", workflow)
        loop = re.search(r'(?m)^[ \t]+for pkg in ([^;\n]+); do\n[ \t]+'
                         r'checked "\$pkg" -p "\$pkg" --lib -- "\$\{core_filters\[@\]\}"$', workflow)
        self.assertIsNotNone(core)
        self.assertIsNotNone(loop)
        selectors.update((suite, core[1].split()) for suite in loop[1].split())
        self.assertEqual(set(selectors), set(gate.REQUIRED))
        for suite, names in gate.REQUIRED.items():
            self.assertEqual(len(names), len(set(names)))
            for name in names:
                with self.subTest(suite=suite, name=name):
                    self.assertTrue(any(f in name for f in selectors[suite]))

    def test_controller_filter_gap(self):
        names = gate.REQUIRED["aurora"]
        missing = "builtin::settings_controller::explicit_controller_never_follows_a_reused_slot"
        self.assertIn(missing, self.check("aurora", fixture(set(names) - {missing}), 1))

    def test_failed_truncated_duplicate_and_zero(self):
        required = gate.REQUIRED["local"]
        good = fixture(required)
        wrong_count = good.replace(f"{len(required)} passed".encode(), f"{len(required)+1} passed".encode())
        self.assertNotEqual(good, wrong_count)
        for stream in (fixture([]), good + good, fixture(required * 2), good.split(b"test result")[0],
                       good.replace(b"... ok", b"... FAILED"), wrong_count,
                       good.replace(b"result: ok", b"result: FAILED"), good + b"private-marker\xff"):
            self.check("local", stream, 1)

    def test_isolated_requires_both_sides_and_rejects_device_claims(self):
        import json
        names = ["floating", "submit", "cancel", "stats", "leaderboard", "all", "drop",
                 "consume", "exchange", "properties"]
        good = dict(scope="isolated-native-loopback", schema="aurora.g11-g13.isolated.v1",
                    status="passed", reason="verified_fixture", device_acceptance=False,
                    live_steam_acceptance=False, physical_ime_verified=False,
                    rows={name: {"guest": True, "host": True} for name in names})
        encode = lambda r: json.dumps(r).encode()
        suite = "g11-g13-isolated"
        self.check(suite, encode(good), 0)
        for key in ["device_acceptance", "live_steam_acceptance", "physical_ime_verified"]:
            self.check(suite, encode(dict(good, **{key: True})), 1)
        for name in names:
            self.check(suite, encode(dict(good, rows={k:v for k,v in good["rows"].items() if k != name})), 1)
        for changed in [{"guest": False, "host": True}, {"guest": True, "host": 1}]:
            self.check(suite, encode(dict(good, rows=dict(good["rows"], submit=changed))), 1)
        for data in [b"", encode(good)+b"private-marker", (b" "*18000)+encode(good),
                     encode(good).replace(b'"status":', b'"status":"passed", "status":')]:
            self.check(suite, data, 1)

    def test_package_and_feature_are_not_interchangeable(self):
        self.check("local", fixture(gate.REQUIRED["depot"]), 1)
        self.check("steamclient", fixture(gate.REQUIRED["steamclient-standalone"]), 2)
        self.check("private-marker", b"", 2)


if __name__ == "__main__":
    unittest.main()
