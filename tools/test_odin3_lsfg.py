"""Tests on synthetic profiles only. Optional isolated full-plugin fixtures
supply the locally installed, hash-pinned main.py, package.json and
live_settings.py. No real settings or plugin loader are used.
"""

import hashlib
import importlib.util
import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest import mock

here = Path(__file__).resolve()
fixture = here.parent / "lsfg-model-fixture"
source = (
    here.parents[1]
    / "apps/desktop/src/bigpicture/quick_access/decky/lsfg/apply_profile.py"
)
if here.parent == Path("/app"):
    source = here.parent / "apply_profile.py"
spec = importlib.util.spec_from_file_location("edit", source)
edit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(edit)


def request(**kwargs):
    return dict(
        {
            "id": 999901,
            "section": "lsfg",
            "patch": {"multiplier": 3},
            "base": "a" * 64,
            "game": None,
            "inherit": False,
        },
        **kwargs,
    )


class Contract(unittest.TestCase):
    def test_only_typed_graphics_edits(self):
        edit.validate(request())
        edit.validate(request(patch={}, inherit=True))
        for key, val in [
            ("id", -1),
            ("id", True),
            ("id", 2**32),
            ("id", "../global"),
            ("section", "opt"),
            ("patch", {"thermal_target_c": 98}),
            ("patch", {"dll_path": "anything"}),
            ("patch", {"fg_enabled": 1}),
            ("patch", {"sgsr_enabled": True}),
            ("patch", {"fg_backend": "unknown"}),
            ("patch", {"multiplier": 1}),
            ("patch", {"multiplier": True}),
            ("patch", {"flow_scale": 0.146}),
            ("patch", {}),
            ("inherit", True),
            ("unrelated", "x"),
        ]:
            with self.subTest(key=key), self.assertRaises(edit.Rejected):
                edit.validate(request(**{key: val}))
        with self.assertRaises(edit.Rejected):
            edit.validate(request(id=0, inherit=True, patch={}))

    def test_hash_before_import(self):
        with self.assertRaisesRegex(edit.Rejected, "version"):
            edit.load_model(b"raise AssertionError()")

    def test_rollback_new_and_existing_files(self):
        for fail in (1, 2, 3):
            with tempfile.TemporaryDirectory() as root:
                folder = Path(root)
                existing = folder / "first.json"
                existing.write_bytes(b"old")
                fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    initial = {
                        (fd, n): edit.read(fd, n)
                        for n in ("first.json", "created.json", "last.json")
                    }
                    changes = {key: (b"changed", 0o600) for key in initial}
                    original = edit.publish
                    count = 0

                    def publish(*args, fail=fail, original=original):
                        nonlocal count
                        count += 1
                        if count == fail:
                            raise OSError("simulated full disk")
                        original(*args)

                    with (
                        mock.patch.object(edit, "publish", publish),
                        self.assertRaises(OSError),
                    ):
                        edit.commit(initial, changes)
                    self.assertEqual({p.name for p in folder.iterdir()}, {"first.json"})
                    self.assertEqual(existing.read_bytes(), b"old")
                    self.assertEqual(
                        stat.S_IMODE(existing.stat().st_mode),
                        initial[(fd, existing.name)][1],
                    )
                finally:
                    os.close(fd)

    def test_external_change_cannot_be_rolled_back_over(self):
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            (folder / "first").write_bytes(b"old")
            fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
            try:
                initial = {(fd, n): edit.read(fd, n) for n in ("first", "last")}
                changes = {key: (b"changed", 0o600) for key in initial}
                original = edit.publish

                def race(d, temp, name, previous):
                    if name == "last":
                        (folder / "first").write_bytes(b"other application")
                        raise OSError("simulated failure")
                    original(d, temp, name, previous)

                with (
                    mock.patch.object(edit, "publish", race),
                    self.assertRaisesRegex(edit.Rejected, "partial"),
                ):
                    edit.commit(initial, changes)
                self.assertEqual((folder / "first").read_bytes(), b"other application")
                with self.assertRaisesRegex(edit.Rejected, "stale"):
                    edit.commit(initial, changes)
                self.assertEqual(len(list(folder.iterdir())), 1)
            finally:
                os.close(fd)


@unittest.skipUnless(fixture.is_dir(), "requires pinned local LSFG backend fixture")
class InstalledProfileModel(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.plugin = self.home / "homebrew/plugins/lsfg-vk-sgsr"
        data = self.home / ".local/share/lsfg-vk-sgsr"
        self.manifest = (
            self.home / ".local/share/vulkan/implicit_layer.d/VkLayer_LSFG_SGSR.json"
        )
        self.manifest.parent.mkdir(parents=True)
        library = data / "versions/0123456789ab/lib/libVkLayer_LSFG_SGSR.so"
        library.parent.mkdir(parents=True)
        library.write_bytes(b"non-executable fixture")
        self.put(
            data / "active.json",
            {"active_version": "0123456789ab", "layer_so": str(library)},
        )
        self.put(self.manifest, {"layer": {"library_path": str(library)}})
        self.root = self.home / ".config/lsfg-vk-sgsr"
        self.games = self.root / "profiles"
        self.cache = self.home / ".cache/lsfg-vk-sgsr/live"
        self.shared = self.home / "tmp/lsfg-sgsr-live"
        for path in (self.plugin / "py_modules", self.games, self.cache, self.shared):
            path.mkdir(parents=True, mode=0o700)
        for name in ("main.py", "package.json", "live_settings.py"):
            path = (
                self.plugin
                / ("py_modules" if name == "live_settings.py" else "")
                / name
            )
            path.write_bytes((fixture / name).read_bytes())
        self.base = edit.load_model((fixture / "live_settings.py").read_bytes())[
            "DEFAULT_PROFILE"
        ]
        self.put(self.root / "global.json", self.base)
        self.game = self.games / "999901.json"

    def put(self, path, data):
        path.write_text(json.dumps(data))

    def read(self, path):
        return json.loads(path.read_bytes())

    def digest(self, path):
        return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None

    def req(self, **kwargs):
        return request(
            base=self.digest(self.root / "global.json"),
            game=self.digest(self.game) if kwargs.get("id") != 0 else None,
            **kwargs,
        )

    def apply(self, req):
        return edit.apply(self.home, self.home / "tmp", req)

    def test_all_sections_and_inheritance(self):
        for mask in range(8):
            self.put(
                self.game,
                dict(
                    self.base,
                    multiplier=4,
                    scale_mode="900p",
                    steam_tamer_enabled=False,
                    override_lsfg=bool(mask & 1),
                    override_sgsr=bool(mask & 2),
                    override_opt=bool(mask & 4),
                ),
            )
            for mirror in (self.cache, self.shared):
                (mirror / self.game.name).unlink(missing_ok=True)
            original = self.digest(self.root / "global.json")
            self.assertEqual(
                self.apply(self.req(section="sgsr", patch={"sgsr_sharpness": 1.15})), 3
            )
            for mirror in (self.cache, self.shared):
                profile = self.read(mirror / self.game.name)
                self.assertEqual(profile["multiplier"], 4 if mask & 1 else 2)
                self.assertEqual(profile["scale_mode"], "900p" if mask & 2 else "auto")
                self.assertEqual(profile["steam_tamer_enabled"], not mask & 4)
                self.assertEqual(profile["sgsr_sharpness"], 1.15)
            self.apply(self.req(section="sgsr", patch={}, inherit=True))
            self.assertFalse(self.read(self.game)["override_sgsr"])
            self.assertEqual(
                self.read(self.cache / self.game.name)["sgsr_sharpness"], 2.0
            )
            self.assertEqual(self.digest(self.root / "global.json"), original)

    def test_global_keeps_explicit_overrides_and_opaque_fields(self):
        other = self.games / "42.json"
        self.put(other, dict(self.base, override_lsfg=True, multiplier=4))
        self.put(self.game, dict(self.base, override_sgsr=True))
        for mirror in (self.cache, self.shared):
            self.put(mirror / other.name, dict(self.base, multiplier=4))
            self.put(mirror / self.game.name, dict(self.base, extra="preserve"))
        hashes = [self.digest(p) for p in (other, self.game)]
        self.apply(self.req(id=0))
        self.assertEqual(hashes, [self.digest(p) for p in (other, self.game)])
        for folder in (self.cache, self.shared):
            self.assertEqual(self.read(folder / other.name)["multiplier"], 4)
            self.assertEqual(self.read(folder / self.game.name)["multiplier"], 3)
            self.assertEqual(self.read(folder / self.game.name)["extra"], "preserve")
            self.assertEqual(self.read(folder / "global.json")["multiplier"], 3)

    def test_mismatch_or_legacy_prevents_publishing(self):
        req = self.req()
        self.put(self.game, {"schema_version": 1})
        with self.assertRaisesRegex(edit.Rejected, "stale"):
            self.apply(req)
        with self.assertRaisesRegex(edit.Rejected, "version"):
            self.apply(self.req())
        self.assertEqual(self.read(self.game), {"schema_version": 1})
        self.assertFalse(list(self.shared.iterdir()))
        self.assertFalse(list(self.cache.iterdir()))

    def test_registration_mismatch_leaves_all_profiles_untouched(self):
        self.put(self.manifest, {"layer": {"library_path": "/wrong"}})
        with self.assertRaisesRegex(edit.Rejected, "runtime"):
            self.apply(self.req())
        self.assertFalse(self.game.exists())
        self.assertFalse(list(self.shared.iterdir()))
        self.assertFalse(list(self.cache.iterdir()))

    def test_unsafe_files_and_changed_plugin_are_rejected(self):
        (self.cache / self.game.name).symlink_to(self.root / "global.json")
        with self.assertRaises(OSError):
            self.apply(self.req())
        self.assertFalse(self.game.exists())
        (self.plugin / "main.py").write_bytes(b"updated")
        with self.assertRaisesRegex(edit.Rejected, "version"):
            self.apply(self.req())
        self.assertFalse(self.game.exists())


if __name__ == "__main__":
    unittest.main()
