"""Run just the KWin cleanup helper against fake children and process lists."""
import ast
import unittest
from pathlib import Path, PurePath
from types import SimpleNamespace
from unittest.mock import Mock, call


class CleanupTest(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).with_name("odin3-session-test.py")
        tree = ast.parse(path.read_text("utf8"))
        tree.body = [
            f for f in tree.body
            if isinstance(f, ast.FunctionDef) and f.name == "finish_kwin"
        ]
        self.kill = Mock()
        self.proc = Mock()
        root = PurePath("mock")
        self.proc.return_value.resolve.return_value = root / "aurora"
        scope = dict(os=SimpleNamespace(kill=self.kill), root=root, proc=self.proc,
                     subprocess=SimpleNamespace(TimeoutExpired=TimeoutError))
        exec(compile(tree, str(path), "exec"), scope)
        self.info = {}
        self.server = Mock()
        self.server.wait.return_value = 0
        self.names = Mock(side_effect=[{3: "aurora", 4: "other"}, {}])
        self.finish = lambda game=None: scope["finish_kwin"](
            game, self.server, self.names, {"sway"}, self.info
        )

    def test_game_timeout_still_waits_and_keeps_failure(self):
        self.info["failure"] = "original"
        game = Mock()
        game.poll.return_value = None
        game.wait.side_effect = TimeoutError
        self.assertFalse(self.finish(game))
        game.wait.assert_called_once_with(2)
        self.kill.assert_called_once_with(3, 15)
        self.server.wait.assert_called_once_with(4)
        self.assertEqual(self.info["failure"], "original")
        self.assertFalse(self.info["clean"])
        self.assertEqual(self.info["cleanup_errors"], ["game_stop"])

    def test_double_timeout(self):
        self.server.wait.side_effect = TimeoutError
        self.assertFalse(self.finish())
        self.assertEqual(self.server.wait.call_args_list, [call(4), call(2)])
        self.server.terminate.assert_called_once_with()
        self.assertNotIn("exit", self.info)
        self.assertFalse(self.info["clean"])

    def test_late_exit_stays_failed(self):
        self.server.wait.side_effect = [TimeoutError(), 0]
        self.assertFalse(self.finish())
        self.assertEqual(self.info["exit"], 0)
        self.assertTrue(self.info["clean"])
        self.assertEqual(self.info["cleanup_errors"], ["server_timeout"])

    def test_abnormal_exit(self):
        for rc in (-11, 1):
            self.names.side_effect = [{}, {}]
            self.server.wait.return_value = rc
            self.assertFalse(self.finish())
            self.assertEqual(self.info, {"exit": rc, "clean": True})

    def test_wrong_path_never_signalled(self):
        self.proc.return_value.resolve.return_value = PurePath("other/aurora")
        self.assertTrue(self.finish())
        self.kill.assert_not_called()

    def test_disappeared_client(self):
        self.kill.side_effect = ProcessLookupError
        self.assertTrue(self.finish())

    def test_unconfirmed_cleanup(self):
        for last in ({"pid": "sway"}, OSError()):
            self.names.side_effect = [{}, last]
            self.assertFalse(self.finish())
            self.assertFalse(self.info["clean"])


if __name__ == "__main__":
    unittest.main()
