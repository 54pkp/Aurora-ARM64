"""Only synthetic libtest streams. Run with python3 -I -B."""
import contextlib
import importlib.util
import io
from pathlib import Path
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

    def test_controller_filter_gap(self):
        names = gate.REQUIRED["aurora"]
        missing = "builtin::settings_controller::explicit_controller_never_follows_a_reused_slot"
        self.assertIn(missing, self.check("aurora", fixture(set(names) - {missing}), 1))

    def test_failed_truncated_duplicate_and_zero(self):
        one = gate.REQUIRED["local"]
        good = fixture(one)
        for stream in (fixture([]), good + good, fixture(one * 2), good.split(b"test result")[0],
                       good.replace(b"... ok", b"... FAILED"), good.replace(b"1 passed", b"2 passed"),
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
