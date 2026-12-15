"""Exercise only the publisher with fake paths and links."""
import ast
import unittest
from pathlib import Path, PurePath
from unittest.mock import MagicMock, call


class PublishTest(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).with_name("odin3-bundle.py")
        tree = ast.parse(path.read_text("utf8"))
        tree.body = [
            f for f in tree.body
            if isinstance(f, ast.FunctionDef) and f.name in {"require", "publish"}
        ]
        self.os = MagicMock()
        scope = {"os": self.os}
        exec(compile(tree, str(path), "exec"), scope)
        self.archive = MagicMock()
        self.checksum = self.archive.with_name.return_value
        self.stream = self.checksum.open.return_value
        self.write = self.stream.__enter__.return_value.write
        self.write.side_effect = len
        self.out = PurePath("demo.tgz")
        self.sums = PurePath("demo.tgz.sha256")
        self.publish = lambda: scope["publish"](self.archive, self.out, self.sums, "ab")

    def test_close_failure_then_retry(self):
        self.stream.__exit__.side_effect = OSError("full")
        with self.assertRaises(OSError):
            self.publish()
        self.os.link.assert_not_called()
        self.stream.__exit__.side_effect = None
        self.publish()
        self.write.assert_called_with(b"ab  demo.tgz\n")
        self.assertEqual(self.os.link.call_args_list, [
            call(self.archive, self.out), call(self.checksum, self.sums)
        ])

    def test_short_write(self):
        self.write.side_effect = lambda data: len(data) - 1
        with self.assertRaises(ValueError):
            self.publish()
        self.os.link.assert_not_called()

    def test_conflict_is_not_overwritten_or_removed(self):
        for results in ([FileExistsError()], [None, FileExistsError()]):
            self.os.reset_mock()
            self.os.link.side_effect = results
            with self.assertRaises(FileExistsError):
                self.publish()
            self.assertEqual(len(self.os.method_calls), len(results))


if __name__ == "__main__":
    unittest.main()
