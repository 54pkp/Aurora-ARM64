"""Static and synthetic runner tests, never run bwrap or a product binary."""
import contextlib
import io
import json
import unittest
from unittest import mock

import s4_3_product_fixtures as qa


class ProductFixtureGateTests(unittest.TestCase):
    def test_plan_is_nonexecuting_and_all_rows_not_run(self):
        with mock.patch.object(qa.subprocess, "run", side_effect=AssertionError("launch")), \
                mock.patch.object(qa, "pinned_artifact", side_effect=AssertionError("read")):
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                self.assertEqual(qa.main([]), 0)
        report = json.loads(output.getvalue())
        self.assertEqual(report["device_qa"], "not_run")
        self.assertEqual(report["fixture_status"], "not_run")
        self.assertEqual(set(report["rows"]), {"L08.11", "L11.08", "G01c.06"})
        self.assertTrue(all(r["product_status"] == "not_run" for r in report["rows"].values()))

    def test_pinned_recipe_uses_isolated_network_and_only_one_exact_test(self):
        p, name, ignored = qa.TESTS["G01c.06"][0]
        cmd = qa.command(p, name, ignored, 9, ["/usr", "/lib"])
        self.assertEqual(cmd[0], "/usr/bin/bwrap")
        self.assertIn("--unshare-all", cmd)
        self.assertIn("--unshare-net", cmd)
        self.assertIn("--unshare-pid", cmd)
        self.assertIn("--die-with-parent", cmd)
        self.assertIn("--clearenv", cmd)
        self.assertNotIn("--share-net", cmd)
        self.assertNotIn("--bind", cmd)
        self.assertNotIn("/home", cmd)
        self.assertNotIn("/etc", cmd)
        self.assertIn("/proc/self/fd/9", cmd)
        tail = cmd[cmd.index("--") + 1:]
        self.assertEqual(tail, ["/runner/test", "--exact", name, "--test-threads", "1",
                                "--format", "pretty", "--color", "never", "--ignored"])
        self.assertNotIn("SSH_AUTH_SOCK", cmd)
        self.assertNotIn("DBUS_SESSION_BUS_ADDRESS", cmd)
        self.assertIn("/s4qa/config", cmd)

    def test_unknown_artifact_runtime_or_test_cannot_construct_command(self):
        p, name, ignored = qa.TESTS["L11.08"][0]
        for package, case, fd, runtime in [
                ("other", name, 3, ["/usr"]),
                (p, "arbitrary_test", 3, ["/usr"]),
                (p, name, 0, ["/usr"]),
                (p, name, 3, ["/usr", "/home"]),
                (p, name, 3, ["/lib"])]:
            with self.assertRaises(qa.Blocked):
                qa.command(package, case, ignored, fd, runtime)

    def test_exact_libtest_output_never_accepts_zero_ignored_or_duplicate(self):
        _, name, _ = qa.TESTS["L11.08"][0]
        good = (f"\nrunning 1 test\ntest {name} ... ok\n\n"
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.01s\n").encode()
        self.assertTrue(qa.exact_pass(good, name))
        for bad in (good.replace(b"running 1 test", b"running 0 tests"),
                    good.replace(b" ... ok", b" ... ignored"),
                    good.replace(b"1 passed", b"0 passed"),
                    good.replace(name.encode(), b"another"),
                    good + good, good[:50], b""):
            self.assertFalse(qa.exact_pass(bad, name))

    def test_non_arm64_rejected_before_artifact_read_or_process(self):
        with mock.patch.object(qa.platform, "system", return_value="Windows"), \
                mock.patch.object(qa, "pinned_artifact", side_effect=AssertionError("read")), \
                mock.patch.object(qa.subprocess, "run", side_effect=AssertionError("launch")):
            with self.assertRaisesRegex(qa.Blocked, "Linux ARM64"):
                qa.run("unreadable", "a"*64, "unreadable", "b"*64)

    def test_failure_output_never_promotes_a_row(self):
        output=io.StringIO()
        with mock.patch.object(qa, "run", side_effect=qa.Blocked("namespace unavailable")), \
                contextlib.redirect_stdout(output):
            code=qa.main(["run", "--client", "/staged/client", "--client-sha256", "a"*64,
                          "--depot", "/staged/depot", "--depot-sha256", "b"*64])
        self.assertEqual(code, 2)
        report=json.loads(output.getvalue())
        self.assertEqual(report["fixture_status"], "blocked")
        self.assertEqual(report["device_qa"], "not_run")
        self.assertTrue(all(row["product_status"]=="not_run" for row in report["rows"].values()))


if __name__ == "__main__":
    unittest.main()
