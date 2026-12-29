"""Offline VDF path/handle consistency tests: temporary fixtures only."""
import contextlib
import hashlib
import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest import mock

import redline_audit as audit


class PortableVdfStampTests(unittest.TestCase):
    def test_stable_existing_file_after_prior_rewrite_has_exact_hash(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.vdf"
            path.write_bytes(b"old")
            earlier = path.stat()
            time.sleep(0.025)
            path.write_bytes(b"new")
            os.utime(path, ns=(earlier.st_atime_ns, earlier.st_mtime_ns))
            observed = audit.vdfs([path.parent], exact_count=1)
            self.assertEqual(observed["hashes"], {"0:fixture.vdf": hashlib.sha256(b"new").hexdigest()})

    def test_equal_length_rewrite_with_restored_mtime_during_read_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.vdf"
            path.write_bytes(b"old")
            initial = path.stat()
            original_open = Path.open

            class Reader:
                def __init__(self, stream):
                    self.stream = stream
                    self.modified = False

                def fileno(self):
                    return self.stream.fileno()

                def read(self, size):
                    chunk = self.stream.read(size)
                    if not self.modified:
                        self.modified = True
                        time.sleep(0.025)
                        with original_open(path, "r+b") as writer:
                            writer.write(b"new")
                        os.utime(path, ns=(initial.st_atime_ns, initial.st_mtime_ns))
                        changed = path.stat()
                        self_id = initial.st_dev, initial.st_ino, initial.st_size, initial.st_mtime_ns
                        assert self_id == (changed.st_dev, changed.st_ino, changed.st_size, changed.st_mtime_ns)
                    return chunk

            @contextlib.contextmanager
            def fixture_open(target, *args, **kwargs):
                if target != path or args != ("rb",) or kwargs:
                    raise AssertionError("unexpected non-fixture read")
                with original_open(target, *args, **kwargs) as stream:
                    yield Reader(stream)

            with mock.patch.object(Path, "open", fixture_open):
                with self.assertRaisesRegex(ValueError, "VDF changed while hashing"):
                    audit.vdfs([path])

    def test_equal_length_replacement_after_read_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "fixture.vdf"
            replacement = path.with_name("replacement.tmp")
            path.write_bytes(b"old")
            replacement.write_bytes(b"new")
            initial = path.stat()
            os.utime(replacement, ns=(initial.st_atime_ns, initial.st_mtime_ns))
            original_open = Path.open

            @contextlib.contextmanager
            def fixture_open(target, *args, **kwargs):
                if target != path or args != ("rb",) or kwargs:
                    raise AssertionError("unexpected non-fixture read")
                with original_open(target, *args, **kwargs) as stream:
                    yield stream
                os.replace(replacement, path)

            with mock.patch.object(Path, "open", fixture_open):
                with self.assertRaisesRegex(ValueError, "VDF changed while hashing"):
                    audit.vdfs([path])
