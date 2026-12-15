"""Only synthetic guest records. No host devices or application sessions."""
import contextlib
import io
import json
from pathlib import Path
import runpy
from types import SimpleNamespace
import unittest
from unittest.mock import patch

mod = runpy.run_path(str(Path(__file__).with_name("kwin_run.py")))
guest = runpy.run_path(str(Path(__file__).with_name("kwin_guest.py")))
# The ARM workflow runs these parser tests before installing guest dependencies.
with patch.dict("sys.modules", PIL=SimpleNamespace(Image=None)):
    ui = runpy.run_path(str(Path(__file__).with_name("check.py")))
NS = 1_000_000_000


def frame(kind, label, second):
    return f"aurora-layer-{kind}: {label} {second * NS}\n".encode()


class Progress(unittest.TestCase):
    def evidence(self, raw, now, navigation=True):
        return guest["step_evidence"](ui["EVENT"], raw, "ime-word", NS, now * NS, navigation)

    def test_multiframe_progress_is_not_a_pass(self):
        raw = frame("ui", "ime-moving", 2)
        for i in range(10, 160, 10):
            raw += frame("present", "ime-moving", i)
        deadline, counts = self.evidence(raw, 155)
        self.assertEqual((deadline, counts["move_present"], counts["quiet_ms"]), (230*NS, 15, 5000))
        self.assertFalse(ui["confirmed"](raw, "ime-word", NS))
        raw += frame("ui", "ime-word", 158)
        self.assertFalse(ui["confirmed"](raw, "ime-word", NS))
        raw += frame("present", "ime-word", 160)
        self.assertTrue(ui["confirmed"](raw, "ime-word", NS))
        self.assertEqual(self.evidence(raw, 161, False)[0], 81*NS)

    def test_stale_late_or_unrelated_events_cannot_renew(self):
        move = frame("ui", "ime-moving", 2)
        shown = frame("present", "ime-moving", 10)
        for raw in (move, shown + move, frame("ui", "ime-moving", 0) + shown,
                    move + frame("present", "ime-moving", 82), move + frame("present", "ime-moving", 150),
                    move + frame("present", "library", 21), move + frame("ui", "ime-word", 4) + shown,
                    move + shown[:-1]):
            self.assertEqual(self.evidence(raw, 90)[0], 81*NS)
        deadline, counts = self.evidence(move + shown*3 + frame("present","ime-moving",9), 95)
        self.assertEqual((deadline, counts["move_present"]), (90*NS, 1))

    def test_hard_limit_and_fixed_diagnostics(self):
        raw = frame("ui", "ime-moving", 2)
        raw += b"".join(frame("present", "ime-moving", at) for at in range(10, 470, 10))
        raw += b"aurora-layer-step: paint\naurora-layer-step: swap\naurora-layer-step: paint\n"
        deadline, counts = self.evidence(raw, 475)
        self.assertEqual(deadline, 481*NS)
        self.assertEqual((counts["step_paint"], counts["step_swap"], counts["target_ui"]), (2, 1, 0))
        self.assertTrue(all(type(value) is int for value in counts.values()))

    def test_private_guest_only_and_no_user_text_on_failure(self):
        with patch.dict(guest["exercise_tcg"].__globals__, check_boundary=lambda: False):
            with self.assertRaises(RuntimeError):
                guest["exercise_tcg"](ui, {}, {}, None, None, None)
        data = dict(stage="pinyin/ime-word", error="RuntimeError", hints=["timeout","not-public"],
                    diagnostics=dict(move_present=13,target_ui=False,step_swap="not-public"))
        out = io.StringIO()
        with self.assertRaises(ValueError), contextlib.redirect_stdout(out):
            mod["Results"]().accept(b"AURORA-VM failed " + json.dumps(data).encode())
        self.assertIn("pinyin/ime-word",out.getvalue())
        self.assertIn("'move_present': 13",out.getvalue())
        self.assertNotIn("not-public",out.getvalue())
        self.assertNotIn("target_ui",out.getvalue())
        self.assertEqual(mod["failure_tags"]({"stage":"private"}),["unknown"])
        for route, steps in ui["ROUTES"].items():
            for _, label in steps:
                stage = route + "/" + label
                self.assertEqual(mod["failure_tags"]({"stage":stage}),[stage])


class Test(unittest.TestCase):
    def check(self, changes=None, mode=None, focus=None):
        rows = mod["Results"]()
        counts = dict(bytes=15, entries=3, profile_files=1, log_files=2, skipped=0, matched_files=0)
        result = dict(stage="complete", steps=77, presented=72, released=5, privacy=counts,
                      tcg=dict(map_ms=[7500, 4000, 3200, 2150, 1000], key_count=30,
                               over_map=2, over_key=1, peak_key_ms=1030))
        for name, data in mod["EXPECTED"]:
            self.assertFalse(rows.success)
            if name == "result":
                data = result
                if changes:
                    changes(result)
            elif focus and name == "focus":
                data = dict(data, **focus)
            elif mode and name == "mode":
                data = dict(data, **mode)
            line = name if data is None else name + " " + json.dumps(data)
            with contextlib.redirect_stdout(io.StringIO()):
                rows.accept(b"AURORA-VM " + line.encode() + b"\n")
        self.assertTrue(rows.finished() and rows.success)

    def test_measured(self):
        self.check()

    def test_missing_or_inconsistent_tcg_measurements(self):
        for change in (dict(map_ms=[12]), dict(over_map=0), dict(over_key=0),
                       dict(key_count=0), dict(peak_key_ms=999), dict(peak_key_ms=True)):
            with self.assertRaises(ValueError):
                self.check(changes=lambda d: d["tcg"].update(change))

    def test_focus_is_mandatory_and_exact(self):
        for change in (dict(initial=True), dict(mapped=False), dict(menu=True),
                       dict(returned=False), dict(presented=1), dict(presented=2.0),
                       dict(returned=1), dict(extra=1)):
            with self.assertRaises(ValueError):
                self.check(focus=change)
        rows = mod["Results"]()
        with contextlib.redirect_stdout(io.StringIO()):
            for name, data in mod["EXPECTED"]:
                if name == "focus":
                    break
                line = name if data is None else name + " " + json.dumps(data)
                rows.accept(b"AURORA-VM " + line.encode() + b"\n")
            with self.assertRaises(ValueError):
                rows.accept(b"AURORA-VM result {}\n")
        self.assertFalse(rows.success)

    def test_failures(self):
        for change in (lambda d: d.update(released=4), lambda d: d.update(presented=72.0),
                       lambda d: d["privacy"].update(skipped=1), lambda d: d.update(log="sample"),
                       lambda d: d["privacy"].update(matched_files=1)):
            with self.assertRaises(ValueError):
                self.check(changes=change)
        for mode in (dict(hz=60), dict(rotation=90), dict(width=1920)):
            with self.assertRaises(ValueError):
                self.check(mode=mode)
        with self.assertRaises(ValueError):
            mod["Results"]().accept(b"AURORA-VM native\n")


if __name__ == "__main__":
    unittest.main()
