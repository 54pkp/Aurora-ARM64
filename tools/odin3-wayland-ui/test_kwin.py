"""Only synthetic guest records. No host devices or application sessions."""
import contextlib
import io
import json
from pathlib import Path
import runpy
import unittest

mod = runpy.run_path(str(Path(__file__).with_name("kwin_run.py")))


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
