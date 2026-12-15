"""Synthetic panel plan checks. No measurements or subprocesses."""

import copy
import json
import unittest
from collections import Counter

if __package__:
    from .odin3_compare.plan import DIAGNOSTICS, MAIN, build_plan, validate_plan
else:
    from odin3_compare.plan import DIAGNOSTICS, MAIN, build_plan, validate_plan


CELL = "120-landscape-rgb10-off"


class PanelPlan(unittest.TestCase):
    def test_documented_pilot(self):
        plan = build_plan(stage="pilot")
        a, b, c = "kwin.stock", "sway-vk.on", "sway-vk.stock"
        block, = plan["blocks"]
        self.assertEqual(block["rounds"], [[a, b, c], [b, c, a], [c, a, b]])
        self.assertEqual((block["cell"], block["trace"]), (CELL, "off"))
        self.assertIsNone(plan["candidates"][a]["requested_renderer"])
        self.assertEqual(validate_plan(plan, stage="pilot")["planned_trials"], 9)
        with self.assertRaises(ValueError):
            build_plan(stage="pilot", diagnostics=["flip-trace"])

    def test_crossed_conditions_and_mirrored_screen(self):
        plan = build_plan()
        cells = set()
        for block in plan["blocks"]:
            t = block["targets"]
            self.assertEqual(block["rounds"][0], block["rounds"][1][::-1])
            self.assertEqual(set(block["rounds"][0]), set(MAIN))
            self.assertEqual((block["role"], block["trace"]), ("main", "off"))
            self.assertEqual((t["scope"], t["mode"], t["output_transform"]),
                             ("panel", [1080, 1920], 3))
            self.assertEqual(t["phases"], ["full", "menu", "resumed"])
            self.assertEqual(t["buffer"], [1080, 1920] if t["wl_transform"] else [1920, 1080])
            hz = t["output_hz"]
            self.assertEqual((t["fps"], t["warmup"], t["submitted"]), (hz, hz // 4, hz * 5))
            cells.add((hz, t["wl_transform"], tuple(t["rgb_bits"]), t["alpha_bits"], t["enhancement"]))
        self.assertEqual(cells, {(hz, wl, (bits,)*3, alpha, effect)
                                 for hz in (60, 120) for wl in (0, 3)
                                 for bits, alpha in ((10, 0), (8, 8)) for effect in ("on", "off")})
        self.assertEqual(validate_plan(json.loads(json.dumps(plan)))["planned_trials"], 160)

    def test_even_and_odd_williams_designs(self):
        for extras, n, count in (([], 5, 2), (["example"], 6, 1)):
            request = dict(stage="repeat", cells=[CELL], extras=extras)
            plan = build_plan(**request)
            rows = plan["blocks"][0]["rounds"]
            self.assertEqual(validate_plan(plan, **request)["planned_trials"], n*n*count)
            for col in zip(*rows):
                self.assertEqual(Counter(col), dict.fromkeys(rows[0], count))
            actual = Counter((a, b) for row in rows for a, b in zip(row, row[1:]))
            self.assertEqual(actual, {(a, b): count for a in rows[0] for b in rows[0] if a != b})

    def test_diagnostics_and_budget(self):
        req = dict(stage="repeat", cells=[CELL], diagnostics=DIAGNOSTICS)
        plan = build_plan(**req, budget=82)
        main, control, trace = plan["blocks"]
        self.assertEqual([b["trace"] for b in (main, control, trace)], ["off", "off", "on"])
        self.assertEqual(len({b["batch"] for b in plan["blocks"]}), 3)
        for row in control["rounds"] + trace["rounds"]:
            self.assertEqual(set(row), {"sway.on", "sway.off", "sway-vk.on", "sway-vk.off"})
        self.assertEqual(validate_plan(plan, **req)["planned_trials"], 82)
        with self.assertRaises(ValueError):
            build_plan(**req, budget=81)

    def test_corruption_and_relabelled_conditions(self):
        req = dict(stage="repeat", cells=[CELL])
        plan = build_plan(**req)
        for key, wrong in (("scope", "virtual"), ("instant", 0), ("enhancement", "on"),
                           ("phases", ["full", "resumed"]), ("output_hz", 60), ("scale", True)):
            altered = copy.deepcopy(plan)
            altered["blocks"][0]["targets"][key] = wrong
            with self.assertRaises(ValueError):
                validate_plan(altered, **req)
        for change in ("reorder", "duplicate", "omit", "trace", "score"):
            altered = copy.deepcopy(plan)
            block = altered["blocks"][0]
            rows = block["rounds"]
            if change == "reorder":
                rows[1].reverse()
            elif change == "duplicate":
                rows[0][0] = rows[0][1]
            elif change == "omit":
                rows.pop()
            elif change == "trace":
                block["trace"] = "on"
            else:
                altered["score"] = 1
            with self.assertRaises(ValueError):
                validate_plan(altered, **req)

    def test_bad_request(self):
        for request in (dict(cells=[]), dict(cells=[CELL, CELL]), dict(extras=["kwin"]),
                        dict(diagnostics=["unknown"]), dict(extras=["invalid value"]), dict(extras="abc"),
                        dict(budget=True), dict(stage="unknown")):
            with self.assertRaises(ValueError):
                build_plan(**request)


if __name__ == "__main__":
    unittest.main()
