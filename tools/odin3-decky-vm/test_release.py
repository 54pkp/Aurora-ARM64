"""In-memory workflow and ZIP binding checks. Never fetch or execute an artifact."""
import copy
import hashlib
import io
from pathlib import Path
import runpy
import tempfile
import unittest
import zipfile

api = runpy.run_path(str(Path(__file__).with_name("release.py")))


class Artifacts(unittest.TestCase):
    def setUp(self):
        self.target = ("sample/team", "a" * 40, 12345678)
        self.run = dict(id=self.target[2], head_sha=self.target[1], head_repository=dict(full_name=self.target[0]),
                        path=".github/workflows/linux-arm64.yml", head_branch="codex/linux-arm64",
                        event="push", status="completed", conclusion="success")
        self.entries = []
        for index, name in enumerate(api["NAMES"]):
            self.entries.append(dict(name=name, id=91 + index, expired=False, size_in_bytes=64,
                                     digest="sha256:" + "b" * 64, workflow_run=dict(id=self.run["id"], head_sha=self.run["head_sha"])))

    def select(self, delta=None, entries=None):
        chosen = self.entries if entries is None else entries
        return api["select"](*self.target, {**self.run, **(delta or {})},
                             dict(total_count=len(chosen), artifacts=chosen))

    def test_release_and_artifacts_must_match(self):
        self.assertEqual(set(self.select()), set(api["NAMES"]))
        for change in ({"event": "pull_request"}, {"id": 2}, {"conclusion": "failure"},
                       {"path": "other.yml"}, {"head_branch": "main"}, {"head_sha": "b"*40},
                       {"head_repository": {"full_name": "another/fork"}}):
            with self.assertRaises(ValueError):
                self.select(change)
        for values in (self.entries[:1], self.entries * 2):
            with self.assertRaises(ValueError):
                self.select(entries=values)
        for changes in (dict(expired=True), dict(id=92), dict(workflow_run=dict(id=1, head_sha="a"*40)),
                        dict(digest="sha256:truncated")):
            changed = copy.deepcopy(self.entries)
            changed[0].update(changes)
            with self.assertRaises(ValueError):
                self.select(entries=changed)

    def test_zip_digest_and_names(self):
        entry = self.entries[0]
        filename = api["NAMES"][entry["name"]]
        for suffix in (filename + ".sha256", "../name", "unexpected", "folder/.sha256"):
            stream = io.BytesIO()
            with zipfile.ZipFile(stream, "w") as z:
                z.writestr(filename, b"data")
                z.writestr(suffix, b"sidecar")
            data = stream.getvalue()
            entry.update(digest="sha256:" + hashlib.sha256(data).hexdigest(), size_in_bytes=len(data))
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp)
                with self.assertRaises(ValueError):
                    api["save"](folder, entry, data[:-1]+b"x")
                if suffix == filename + ".sha256":
                    self.assertEqual(api["save"](folder, entry, data).read_bytes(), b"data")
                else:
                    with self.assertRaises(ValueError):
                        api["save"](folder, entry, data)


if __name__ == "__main__":
    unittest.main()
