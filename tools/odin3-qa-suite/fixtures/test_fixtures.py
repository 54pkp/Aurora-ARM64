import hashlib
import json
import os
import unittest
from unittest import mock

from fixture_gate import FILES, MANIFEST, SOURCE, FixtureGate, GateError, sample
from mock_backend import MockBackend


class FixtureTests(unittest.TestCase):
    def test_seed_is_inert_and_scoped(self):
        seed = sample()
        self.assertTrue(all(x["id"].startswith("agy-test-") for x in seed["shortcuts"]))
        self.assertTrue(all(x["launchable"] is False for x in seed["shortcuts"]))
        with FixtureGate() as run:
            self.assertTrue(run.root.name.startswith("agy-test-run-"))
            self.assertEqual(set(run.verify()), set(FILES))
            self.assertEqual(json.loads((run.root / MANIFEST).read_bytes())["source"], SOURCE)
        self.assertFalse(run.root.exists())

    def test_restore_recovers_changed_and_missing_bytes_and_hashes(self):
        with FixtureGate() as run:
            before = {name: (run.root / name).read_bytes() for name in (*FILES, MANIFEST)}
            snapshot = run.verify()
            (run.root / "catalog.json").write_bytes(b"fixture operator changed bytes\r\n")
            (run.root / "state.json").unlink()
            with self.assertRaisesRegex(GateError, "bytes differ"):
                run.verify()
            self.assertEqual(run.restore(), snapshot)
            self.assertEqual(run.restore(), snapshot)  # Idempotent.
            for name, content in before.items():
                self.assertEqual((run.root / name).read_bytes(), content)
                if name in FILES:
                    self.assertEqual(snapshot[name]["sha256"], hashlib.sha256(content).hexdigest())

    def test_unexpected_entry_blocks_the_entire_restore(self):
        with FixtureGate() as run:
            pending = run.root / "catalog.json"
            pending.write_bytes(b"synthetic changed")
            unexpected = run.root / "agy-test-unknown"
            unexpected.write_bytes(b"fixture sentinel")
            try:
                with self.assertRaisesRegex(GateError, "unexpected file"):
                    run.restore()
                self.assertEqual(pending.read_bytes(), b"synthetic changed")
                self.assertEqual(unexpected.read_bytes(), b"fixture sentinel")
            finally:
                unexpected.unlink()

    def test_manifest_is_not_trusted_when_changed(self):
        with FixtureGate() as run:
            path = run.root / MANIFEST
            original = path.read_bytes()
            path.write_bytes(b"not the local manifest")
            try:
                with self.assertRaisesRegex(GateError, "manifest changed"):
                    run.restore()
            finally:
                path.write_bytes(original)

    def test_hard_link_cannot_read_or_overwrite_another_fixture(self):
        with FixtureGate() as other, FixtureGate() as run:
            source = other.root / "state.json"
            original = source.read_bytes()
            target = run.root / "state.json"
            target.unlink()
            try:
                os.link(source, target)
            except OSError as error:
                self.skipTest(f"filesystem does not support fixture hardlinks: {error}")
            try:
                with self.assertRaisesRegex(GateError, "linked"):
                    run.restore()
                with self.assertRaisesRegex(GateError, "linked"):
                    run.read_json("state.json")
            finally:
                target.unlink()
            self.assertEqual(source.read_bytes(), original)

    def test_context_restores_and_closes_after_operation_error(self):
        with self.assertRaisesRegex(ValueError, "simulated failure"):
            with FixtureGate() as run:
                (run.root / "state.json").write_bytes(b"only synthetic")
                raise ValueError("simulated failure")
        self.assertFalse(run.root.exists())


class BackendTests(unittest.TestCase):
    def test_read_samples_are_offline_and_labelled(self):
        with mock.patch("socket.socket", side_effect=AssertionError("unexpected socket")), FixtureGate() as run:
            backend = MockBackend(run)
            response = backend.read("store", "android-search", "gallery")
            self.assertEqual(response["device_qa"], "not_run")
            self.assertEqual([row["id"] for row in response["data"]], ["agy-test-store-gallery"])
            self.assertEqual(backend.read("store", "android-search")["data"], [])
            emulation = backend.read("emulation", "catalog")
            self.assertEqual(emulation["source"], SOURCE)
            self.assertEqual(len(emulation["data"]), 2)
            wine = backend.read("wine", "compat-state")["data"]
            self.assertEqual(wine["type"], "UpdateState")
            self.assertIn(wine["state"]["default_tool"], wine["state"]["installed"])
            self.assertNotIn(wine["state"]["selections"]["agy-test-sample-game"], wine["state"]["installed"])

    def test_store_failure_cancel_retry_and_repeated_settle_never_duplicate(self):
        app = "agy-test-store-gallery"
        with FixtureGate() as run:
            backend = MockBackend(run)
            task = backend.begin("store", app, "update", "2.0.0")
            self.assertEqual(backend.begin("store", app, "update", "2.0.0")["id"], task["id"])
            backend.settle("store", task["id"], "failed")
            cancel = backend.begin("store", app, "update", "2.0.0")
            backend.settle("store", cancel["id"], "cancelled")
            self.assertEqual(backend.read("store", "status")["data"]["installed"], {app: "1.0.0"})
            retry = backend.begin("store", app, "update", "2.0.0")
            self.assertEqual(len({task["id"], cancel["id"], retry["id"]}), 3)
            done = backend.settle("store", retry["id"], "success")
            self.assertEqual(backend.settle("store", retry["id"], "failed"), done)
            self.assertEqual(backend.read("store", "status")["data"]["installed"], {app: "2.0.0"})
            with self.assertRaisesRegex(GateError, "already installed"):
                backend.begin("store", app, "install", "2.0.0")

    def test_emulator_replacement_and_owned_shortcut_removal(self):
        with FixtureGate() as run:
            backend = MockBackend(run)
            replace = backend.begin("emulation", "agy-test-emulator-alpha", "replace", "2.0.0")
            backend.settle("emulation", replace["id"], "success")
            self.assertEqual(backend.read("emulation", "status")["data"]["installed"],
                             {"agy-test-emulator-alpha": "2.0.0"})
            remove = backend.begin("store", "agy-test-store-gallery", "remove")
            backend.settle("store", remove["id"], "success")
            self.assertEqual([row["id"] for row in backend.read("store", "shortcuts")["data"]],
                             ["agy-test-shortcut-gallery-user"])
            self.assertEqual(len(backend.read("emulation", "shortcuts")["data"]), 1)

    def test_wine_use_guard_and_unknown_inputs_do_not_mutate(self):
        with FixtureGate() as run:
            before = run.verify()
            backend = MockBackend(run)
            with self.assertRaisesRegex(GateError, "in use"):
                backend.begin("wine", "agy-test-proton-preview", "remove")
            with self.assertRaisesRegex(GateError, "not a catalog fixture"):
                backend.begin("store", "other-id", "install", "1.0.0")
            with self.assertRaisesRegex(GateError, "unknown fixture task"):
                backend.settle("store", "agy-test-task-404", "success")
            self.assertEqual(run.verify(), before)


if __name__ == "__main__":
    unittest.main()
