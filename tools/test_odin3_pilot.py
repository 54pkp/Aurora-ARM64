"""Synthetic pilot receipts. No compositor, process, network or device access."""
import copy
import json
import unittest

if __package__:
    from .odin3_compare.pilot import generate, audit
    from .test_odin3_ranking import pilot
else:
    from odin3_compare.pilot import generate, audit
    from test_odin3_ranking import pilot


BATCH = "a1" * 16


def complete():
    form = generate(BATCH)
    doc = form["archive"] = pilot()
    form["preflight"] = dict.fromkeys(form["preflight"], True)
    for end in form["round_end"]:
        end.update({k: True for k, v in end.items() if v is None})
    for slot, row in zip(form["slots"], doc["runs"]):
        key = slot["pilot_id"]
        row.update(pilot_id=key, zero_copy_interruption=True)
        row["selection"]["pilot_id"] = key
        row["totals"].update(submitted=600, presented=600)
        form["checks"][key] = dict.fromkeys(form["checks"][key], True)
        form["checks"][key]["interrupted"] = False
    return form


class PilotTest(unittest.TestCase):
    def test_empty_is_blocked_and_fixed(self):
        form = generate(BATCH)
        self.assertEqual(len({s["pilot_id"] for s in form["slots"]}), 9)
        self.assertEqual(form, generate(BATCH))
        self.assertFalse(audit(BATCH, form)["capture_ready"])
        with self.assertRaises(ValueError):
            audit("b2" * 16, form)
        form["slots"][0]["trial"] = True
        with self.assertRaises(ValueError):
            audit(BATCH, form)

    def test_complete_redacted(self):
        form = complete()
        result = audit(BATCH, form)
        self.assertTrue(result["capture_ready"])
        self.assertTrue(result["scanout_ready"])
        self.assertNotIn("private-id", json.dumps(result))
        self.assertNotIn("choice", json.dumps(result))
        for row in form["archive"]["runs"]:
            del row["selection"]
        self.assertTrue(audit(BATCH, form)["scanout_ready"])

    def test_wrong_order_and_renumbering(self):
        form = complete()
        rows = form["archive"]["runs"]
        rows[1], rows[2] = rows[2], rows[1]
        rows[4], rows[5] = rows[5], rows[4]
        rows[7], rows[8] = rows[8], rows[7]
        self.assertFalse(audit(BATCH, form)["capture_ready"])
        form = complete()
        a, b = form["archive"]["runs"][:2]
        a["selection"], b["selection"] = b["selection"], a["selection"]
        a["selection"]["trial"], b["selection"]["trial"] = 1, 2
        self.assertFalse(audit(BATCH, form)["capture_ready"])

    def test_interruption_and_recovery(self):
        form = complete()
        form["round_end"][1]["brightness_restored"] = 1
        token = form["slots"][4]["pilot_id"]
        form["checks"][token]["interrupted"] = True
        result = audit(BATCH, form)
        self.assertFalse(result["capture_ready"])
        self.assertEqual(result["rounds"][1]["blockers"], ["brightness_restored"])
        self.assertIn("interrupted", result["rounds"][1]["trials"][1]["blockers"])
        form["round_end"].reverse()
        with self.assertRaises(ValueError):
            audit(BATCH, form)

    def test_failed_missing_or_mixed(self):
        for change in (lambda d: d["runs"].pop(), lambda d: d["runs"].append(d["runs"][0]),
                       lambda d: d.update(brightness_restored=False),
                       lambda d: d["runs"][1].update(exit_code=2),
                       lambda d: d["runs"][1].update(pilot_id=d["runs"][0]["pilot_id"]),
                       lambda d: d["runs"][1].update(compositor_version="v2"),
                       lambda d: d["runs"][1].update(scope="virtual"),
                       lambda d: d["runs"][1].update(pre_rotated=True),
                       lambda d: d["runs"][1].update(atomic_failures=1),
                       lambda d: d["runs"][1]["panel_timing"].update(
                           clock_khz=288240, refresh_mhz=120100),
                       lambda d: d["runs"][1]["phases"]["menu"].update(planes=[[47]])):
            form = complete()
            change(form["archive"])
            self.assertFalse(audit(BATCH, form)["capture_ready"])

    def test_preflight_is_not_a_measurement(self):
        form = complete()
        form["preflight"]["free_dedicated_seat"] = 1
        result = audit(BATCH, form)
        self.assertEqual(result["preflight_missing"], ["free_dedicated_seat"])
        self.assertFalse(result["capture_ready"])
        form = complete()
        del form["archive"]["runs"][1]["phases"]["full"]["refresh_ns"]
        self.assertFalse(audit(BATCH, form)["capture_ready"])
        form = complete()
        form["archive"]["runs"][1]["selection"]["block"] = "private-marker"
        result = audit(BATCH, form)
        self.assertFalse(result["capture_ready"])
        self.assertNotIn("private-marker", json.dumps(result))

    def test_continuous_and_non_direct_control(self):
        form = complete()
        r = form["archive"]["runs"][0]
        r["phases"]["menu"] = copy.deepcopy(r["phases"]["full"])
        r["totals"]["zero_copy"] = 180
        r["zero_copy_interruption"] = False
        self.assertTrue(audit(BATCH, form)["scanout_ready"])
        form = complete()
        r = form["archive"]["runs"][0]
        for stage in ("full", "resumed"):
            r["phases"][stage] = copy.deepcopy(r["phases"]["menu"])
        r.update(zero_copy_interruption=None, first_zero_after_close_ms=None,
                 sustained_zero_after_close_ms=None, paced_zero_after_close_ms=None)
        r["totals"]["zero_copy"] = 0
        result = audit(BATCH, form)
        self.assertTrue(result["capture_ready"])
        self.assertFalse(result["scanout_ready"])


if __name__ == "__main__":
    unittest.main()
