"""Only synthetic guest records. No host devices or application sessions."""
import contextlib
import io
import json
from pathlib import Path
import runpy
import unittest

mod = runpy.run_path(str(Path(__file__).with_name("kwin_run.py")))


class Test(unittest.TestCase):
    def check(self, changes=None, mode=None):
        rows = mod["Results"]()
        counts = dict(bytes=15, entries=3, profile_files=1, log_files=2, skipped=0, matched_files=0)
        result = dict(stage="complete", steps=77, presented=72, released=5, privacy=counts)
        for name, data in mod["EXPECTED"]:
            self.assertFalse(rows.success)
            if name == "result":
                data = result
                if changes:
                    changes(result)
            elif mode and name == "mode":
                data = dict(data, **mode)
            line = name if data is None else name + " " + json.dumps(data)
            with contextlib.redirect_stdout(io.StringIO()):
                rows.accept(b"AURORA-VM " + line.encode() + b"\n")
        self.assertTrue(rows.finished() and rows.success)

    def test_measured(self):
        self.check()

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
