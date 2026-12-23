import unittest
from unittest import mock

from emulation_preview import EmulationPreview
from fixture_gate import FILES, MANIFEST, SOURCE, FixtureGate, GateError
from mock_backend import MockBackend


ALPHA = "agy-test-emulator-alpha"
BETA = "agy-test-emulator-beta"


class EmulationPreviewTests(unittest.TestCase):
    def setUp(self):
        for name in ("socket.socket", "subprocess.Popen", "os.system"):
            self.enter_forbidden(name)

    def enter_forbidden(self, name):
        patch = mock.patch(name, side_effect=AssertionError("Unexpected live action: " + name))
        patch.start()
        self.addCleanup(patch.stop)

    def test_install_preview_and_remove_only_owned_fixture_then_restore_bytes(self):
        with FixtureGate() as sibling, FixtureGate() as run:
            before = {name: (run.root / name).read_bytes() for name in (*FILES, MANIFEST)}
            before_hashes, sibling_hashes = run.verify(), sibling.verify()
            backend, preview = MockBackend(run), EmulationPreview(run)
            untouched = run.read_json("state.json")
            original_rows = run.read_json("shortcuts.json")
            with self.assertRaisesRegex(GateError, "not installed"):
                preview.create_shortcut(BETA)

            install = backend.begin("emulation", BETA, "install", "1.0.0")
            with self.assertRaisesRegex(GateError, "not installed"):
                preview.create_shortcut(BETA)
            backend.settle("emulation", install["id"], "success")
            row = preview.create_shortcut(BETA)
            self.assertIs(row["launchable"], False)
            self.assertEqual(row["argv"], [])
            self.assertEqual(preview.create_shortcut(BETA), row)
            self.assertEqual(run.read_json("shortcuts.json"), [*original_rows, row])
            self.assertEqual(preview.launch_preview(row["id"]), {
                "source": SOURCE, "device_qa": "not_run", "shortcut_id": row["id"],
                "app": BETA, "version": "1.0.0", "launchable": False,
                "result": "intent_only_no_process",
            })

            user = {**row, "id": row["id"] + "-user", "origin": "user-fixture"}
            run.write_json("shortcuts.json", [*original_rows, row, user])
            remove = backend.begin("emulation", BETA, "remove")
            with self.assertRaisesRegex(GateError, "pending task"):
                preview.launch_preview(row["id"])
            backend.settle("emulation", remove["id"], "success")
            with self.assertRaisesRegex(GateError, "not installed"):
                preview.launch_preview(row["id"])
            self.assertEqual(run.read_json("shortcuts.json"), [*original_rows, user])
            after = run.read_json("state.json")
            self.assertEqual(after["emulation"]["installed"], {ALPHA: "1.0.0"})
            self.assertEqual(after["store"], untouched["store"])
            self.assertEqual(after["wine"], untouched["wine"])
            self.assertEqual(run.restore(), before_hashes)
            self.assertEqual({name: (run.root / name).read_bytes() for name in before}, before)
            self.assertEqual(sibling.verify(), sibling_hashes)
        self.assertFalse(run.root.exists())
        self.assertFalse(sibling.root.exists())

    def test_replace_and_update_keep_old_version_on_cancel_or_failure(self):
        for operation in ("replace", "update"):
            with self.subTest(operation=operation), FixtureGate() as run:
                backend, preview = MockBackend(run), EmulationPreview(run)
                row = preview.create_shortcut(ALPHA)
                for outcome in ("cancelled", "failed", "success"):
                    task = backend.begin("emulation", ALPHA, operation, "2.0.0")
                    self.assertEqual(backend.begin("emulation", ALPHA, operation, "2.0.0"), task)
                    done = backend.settle("emulation", task["id"], outcome)
                    self.assertEqual(backend.settle("emulation", task["id"], "success"), done)
                    installed = backend.read("emulation", "status")["data"]["installed"]
                    self.assertEqual(installed, {ALPHA: "2.0.0" if outcome == "success" else "1.0.0"})
                    with self.assertRaisesRegex(GateError, "binding changed"):
                        preview.launch_preview(row["id"])

    def test_existing_foreign_or_changed_receipt_does_not_authorize_preview(self):
        with FixtureGate() as run:
            preview, stranger = EmulationPreview(run), EmulationPreview(run)
            with self.assertRaisesRegex(GateError, "not a synthetic emulator id"):
                preview.create_shortcut("/etc/passwd")
            row = preview.create_shortcut(ALPHA)
            with self.assertRaisesRegex(GateError, "already exists"):
                stranger.create_shortcut(ALPHA)
            with self.assertRaisesRegex(GateError, "no owned synthetic"):
                stranger.launch_preview(row["id"])
            rows = run.read_json("shortcuts.json")
            for not_false in (True, 0):
                with self.subTest(launchable=not_false):
                    rows[-1]["launchable"] = not_false
                    run.write_json("shortcuts.json", rows)
                    with self.assertRaisesRegex(GateError, "binding changed"):
                        preview.launch_preview(row["id"])
                    with self.assertRaisesRegex(GateError, "receipt changed"):
                        preview.create_shortcut(ALPHA)
                    self.assertEqual(run.read_json("shortcuts.json"), rows)


if __name__ == "__main__":
    unittest.main()
