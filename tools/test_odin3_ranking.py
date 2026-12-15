"""Synthetic measurements only, including all supplemental declarations."""

import copy
import json
import unittest

if __package__:
    from .odin3_compare.ranking import DIRECT, FEATURES, assess, compare
    from . import test_odin3_compositor_compare as fixtures
else:
    from odin3_compare.ranking import DIRECT, FEATURES, assess, compare
    import test_odin3_compositor_compare as fixtures


def pilot():
    doc = fixtures.SyntheticComparison.panel()
    template = doc["runs"].pop()
    doc["comparison"].update(client_version="demo", probe_version="fixture")
    for phase in template["phases"].values():
        del phase["flips"]
        phase["max_interval_ms"] = 10
    for i, arm in enumerate("ABCBCACAB", 1):
        row = copy.deepcopy(template)
        row.update(compositor="kwin" if arm == "A" else "sway-vk",
                   renderer="gl" if arm == "A" else "vulkan", compositor_version="v1",
                   variant="on" if arm == "B" else "stock", opening_ms=12,
                   first_zero_after_close_ms=4, sustained_zero_after_close_ms=4,
                   paced_zero_after_close_ms=4, teardown_ms=8,
                   pacing={"long": 0, "max_interval_ms": 10, "interval_ms": [8, 9, 10]},
                   panel_timing=dict(width=1080, height=1920, htotal=1200, vtotal=2000,
                                     clock_khz=288000, refresh_mhz=120000))
        row["selection"] = dict(
            features=dict.fromkeys(FEATURES, True), trial=i, block="test", role="main",
            trace=False, controls_verified=True, effect_profile="off",
            games={"private-id": dict(scope="panel", wl_transform=0, **dict.fromkeys(DIRECT, True))},
            physical_input_measurement=True, input_to_photon_ms={"A": 12, "B": 10, "C": 11}[arm])
        doc["runs"].append(row)
    return doc


def review(doc, margin=0):
    result = assess(doc, games=["private-id"], margin_ms=margin)
    assert result["winner"] is None and "private-id" not in json.dumps(result)
    return result["cases"][0]


class RankingTests(unittest.TestCase):
    def test_order_is_lost_in_aggregates(self):
        doc = pilot()
        self.assertEqual(review(doc)["choice"], "sway-vk.on")
        self.assertEqual(review(compare([doc]))["status"], "order_unknown")
        doc["runs"].sort(key=lambda r: (r["compositor"], r["variant"]))
        self.assertEqual(review(doc)["status"], "unpaired")

    def test_virtual_and_traced_never_promoted(self):
        self.assertEqual(review(fixtures.SyntheticComparison.egl())["status"], "virtual_only")
        self.assertEqual(review(fixtures.SyntheticComparison.panel())["status"], "diagnostic_only")

    def test_required_evidence(self):
        for field in ("hdr", "full_suite"):
            doc = pilot()
            doc["runs"][3]["selection"]["features"][field] = 1
            self.assertIn(field, review(doc)["gaps"])
        doc = pilot()
        doc["runs"][1]["selection"]["games"]["private-id"]["scope"] = "virtual"
        self.assertIn("per_game_scanout", review(doc)["gaps"])
        self.assertIsNone(assess(pilot())["cases"][0]["choice"])
        for key, bad in (("trial", 1), ("effect_profile", "other"), ("role", "diagnostic")):
            doc = pilot()
            doc["runs"][1]["selection"][key] = bad
            self.assertIn("matched_setup", review(doc)["gaps"])

    def test_distinct_formats_and_modes_do_not_pair(self):
        for change in (dict(rgb_bits=[8]*3, alpha_bits=8),
                       dict(pre_rotated=True, wl_transform=3, buffer=[1080, 1920]),
                       dict(panel_timing=None)):
            doc = pilot()
            if "panel_timing" in change:
                del doc["runs"][0]["panel_timing"]
            else:
                doc["runs"][0].update(change)
            result = assess(doc, games=["private-id"], margin_ms=0)
            self.assertEqual(len(result["cases"]), 2)
            self.assertTrue(all(r["choice"] is None for r in result["cases"]))

    def test_actual_input_latency_and_conflicting_rounds(self):
        doc = pilot()
        self.assertEqual(review(doc, None)["status"], "margin_unknown")
        doc["runs"][1]["selection"]["input_to_photon_ms"] = 20
        self.assertIsNone(review(doc)["choice"])
        del doc["runs"][1]["selection"]["input_to_photon_ms"]
        self.assertEqual(review(doc)["status"], "timing_missing")

    def test_slow_sustained_recovery_cannot_be_ignored(self):
        doc = pilot()
        doc["runs"][1]["paced_zero_after_close_ms"] = 180
        self.assertIsNone(review(doc)["choice"])
        doc["runs"].append({"compositor": "kwin", "exit_code": 1})
        self.assertEqual(review(doc)["status"], "order_unknown")

    def test_menu_needs_a_complete_observed_plane(self):
        for change in (dict(planes=[[47]]), dict(observations=0), dict(verdict="conflicting"),
                       dict(hardware=59), dict(planes=[[47, "XR24", 8, "0x1", 1080, 1920, 1080, 1920]])):
            with self.subTest(change=change):
                doc = pilot()
                doc["runs"][1]["phases"]["menu"].update(change)
                case = review(doc)
                self.assertIsNone(case["choice"])
                self.assertIn("physical_path", case["gaps"])

    def test_losses_in_stable_segments_do_not_count_as_complete(self):
        for stage in ("full", "menu", "resumed", None):
            with self.subTest(stage=stage):
                doc = pilot()
                for r in doc["runs"]:
                    r["totals"].update(submitted=181, discarded=1)
                    if stage:
                        r["phases"][stage]["submitted"] += 1
                self.assertEqual(review(doc)["choice"], None if stage else "sway-vk.on")

    def test_continuous_menu_has_no_recovery_advantage(self):
        doc = pilot()
        for r in doc["runs"]:
            r["zero_copy_interruption"] = True
        self.assertEqual(review(doc)["choice"], "sway-vk.on")
        for i, r in enumerate(doc["runs"]):
            r["phases"]["menu"] = copy.deepcopy(r["phases"]["full"])
            r["totals"]["zero_copy"] = 180
            r["zero_copy_interruption"] = False
            if i == 0:
                self.assertIn("physical_path", review(doc)["gaps"])
        # A post-close delay cannot reverse a comparison with no interruption.
        doc["runs"][1].update(sustained_zero_after_close_ms=80, paced_zero_after_close_ms=80)
        self.assertEqual(review(doc)["choice"], "sway-vk.on")
        for r in doc["runs"]:
            r["selection"]["input_to_photon_ms"] = 12
        self.assertIsNone(review(doc)["choice"])

    def test_missing_phase_timing_is_not_a_win(self):
        for key in ("interval_ms", "latency_ms"):
            doc = pilot()
            del doc["runs"][1]["phases"]["menu"][key]
            self.assertEqual(review(doc)["status"], "timing_missing")

    def test_energy_only_with_declared_margin_and_verified_window(self):
        doc = pilot()
        self.assertEqual(review(doc, 2)["status"], "energy_missing")
        for row in doc["runs"]:
            row["selection"]["energy"] = dict(scope="whole_system", matched_window=True,
                window="independent_steady",
                controls_verified=True, joules=100 if row["compositor"] == "kwin" else 120,
                seconds=60, presented=7000)
        self.assertEqual(review(doc, 2)["choice"], "kwin.stock")
        self.assertEqual(review(doc, 0)["choice"], "sway-vk.on")
        doc["runs"][1]["selection"]["energy"]["seconds"] = 500
        self.assertEqual(review(doc, 2)["status"], "energy_missing")
        doc["runs"][1]["selection"]["energy"].update(seconds=60, scope="battery")
        self.assertEqual(review(doc, 2)["status"], "energy_missing")
        with self.assertRaises(ValueError):
            assess(doc, margin_ms=float("nan"))


if __name__ == "__main__":
    unittest.main()
