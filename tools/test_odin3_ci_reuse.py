#!/usr/bin/env python3
"""Offline workflow regressions. No repository tokens, real artifacts or build."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/linux-arm64.yml"


class SuiteIsolation(unittest.TestCase):
    def test_independent_steps_keep_their_prerequisites(self):
        text = WORKFLOW.read_text("utf-8").split("  linux-arm64-tests:\n", 1)[1]
        for step, prerequisite in [
            ("Run platform-neutral tests", "deps"),
            ("Test the four pure Odin Play scope policies", "deps"),
            ("Exercise suspend and resume with a private D-Bus peer", "deps"),
            ("Check shortcut launch, controller UI and local metadata on ARM64", "sdk"),
        ]:
            body = text.split("      - name: " + step + "\n", 1)[1].split("\n      - ", 1)[0]
            self.assertIn("!cancelled() && steps.%s.outcome == 'success'" % prerequisite, body)
            self.assertNotIn("continue-on-error", body)
        self.assertIn('exit "$failures"', text)
        self.assertIn('exit "$failed"', text)
        self.assertIn("set -eo pipefail", text)

    def test_actual_checked_function_collects_timeout_and_audit_then_continues(self):
        text = WORKFLOW.read_text("utf-8")
        core = textwrap.dedent(re.search(r"(?ms)^          failures=0\n.+?(?=^          core_filters=\()", text).group(0))
        git = shutil.which("git")
        bash = (Path(git).resolve().parents[1] / "bin/bash.exe") if git and os.name == "nt" else shutil.which("bash")
        self.assertTrue(bash and Path(bash).is_file(), "Bash is required for the offline test")
        # Exercise the actual workflow function with a real, short timeout and synthetic commands.
        harness = r'''
set -e -o pipefail
RUNNER_TEMP=. rustlib=. artifacts=unused
mktemp() { echo /dev/null; }
timeout() {
  case "$tag" in
    hang) command timeout -k 1s 0.1s bash -c 'sleep 5';;
    runbad) return 7;;
    *) printf 'synthetic success\n';;
  esac
}
python3() { printf 'audit:%s\n' "$tag"; if [[ "$tag" == auditbad ]]; then return 9; fi; }
''' + core + r'''
for tag in hang runbad auditbad after; do checked "$tag" -- synthetic; done
printf 'after:%s\n' "$failures"
exit "$failures"
'''
        result = subprocess.run([str(bash), "-s"], input=harness, capture_output=True, text=True, timeout=20)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 1, output)
        for expected in ("hang runner_rc=124 audit_rc=0", "runbad runner_rc=7 audit_rc=0",
                         "auditbad runner_rc=0 audit_rc=9", "audit:after", "after:1"):
            self.assertIn(expected, output)


if __name__ == "__main__":
    unittest.main()
