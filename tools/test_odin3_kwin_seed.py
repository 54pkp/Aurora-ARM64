"""Run only the first-login copy fragment, with mock commands and disposable files."""
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "packaging/odin3/start-aurora-wayland"
SH = shutil.which("sh")

# No compositor, exec, process signals, or external file utilities. Emulate
# exclusive publication with noclobber, leaving cleanup to TemporaryDirectory.
MOCK = r"""
set -eu
PATH=/no-commands
original='source dir'
XDG_CONFIG_HOME='private dir'
AURORA_WAYLAND_SESSION=drm
mktemp() {
    [ "$1" = -- ] && [ "$2" = "$XDG_CONFIG_HOME/.kwinoutputconfig.XXXXXX" ] || exit 90
    : > "$XDG_CONFIG_HOME/.seed"
    printf '%s\n' "$XDG_CONFIG_HOME/.seed"
}
cat() {
    [ "$1" = "$original/kwinoutputconfig.json" ] || exit 91
    case "$mode" in
        short) printf 'partial'; return 1 ;;
        empty) return 0 ;;
        race) printf 'other' > "$XDG_CONFIG_HOME/kwinoutputconfig.json" ;;
    esac
    printf 'complete\n'
}
ln() {
    [ "$1" = -T ] && [ "$2" = -- ] || exit 92
    [ "$mode" != link_error ] || return 1
    IFS= read -r line < "$3"
    (set -C; printf '%s\n' "$line" > "$4")
}
rm() {
    [ "$1" = -f ] && [ "$2" = -- ] && [ "$3" = "$XDG_CONFIG_HOME/.seed" ] || exit 93
    printf 'cleaned\n'
}
"""


@unittest.skipUnless(SH, "requires a POSIX shell")
class FirstLogin(unittest.TestCase):
    def setUp(self):
        sandbox = tempfile.TemporaryDirectory()
        self.addCleanup(sandbox.cleanup)
        self.base = Path(sandbox.name)
        self.dest = self.base / "private dir/kwinoutputconfig.json"
        self.dest.parent.mkdir()
        source = self.base / "source dir/kwinoutputconfig.json"
        source.parent.mkdir()
        source.write_bytes(b"complete\n")
        text = SCRIPT.read_text(encoding="utf8")
        start = text.index('if [ "$AURORA_WAYLAND_SESSION" = drm ]')
        self.fragment = text[start:text.index("# KWin splits", start)]

    def simulate(self, mode):
        body = MOCK + "\nmode=" + mode + "\n" + self.fragment + "\nprintf 'ready\\n'\n"
        return subprocess.run([SH, "-s"], input=body, text=True, cwd=self.base,
                              env={"PATH": ""}, capture_output=True, timeout=5)

    def test_failure_then_retry(self):
        for mode in ("short", "empty", "link_error"):
            result = self.simulate(mode)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout.splitlines(), ["cleaned"])
            self.assertFalse(self.dest.exists())
        result = self.simulate("ok")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["cleaned", "ready"])
        self.assertEqual(self.dest.read_bytes(), b"complete\n")

    def test_existing_and_concurrent_winner_survive(self):
        result = self.simulate("race")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout.splitlines(), ["cleaned"])
        self.assertEqual(self.dest.read_bytes(), b"other")
        result = self.simulate("short")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["ready"])
        self.assertEqual(self.dest.read_bytes(), b"other")


if __name__ == "__main__":
    unittest.main()
