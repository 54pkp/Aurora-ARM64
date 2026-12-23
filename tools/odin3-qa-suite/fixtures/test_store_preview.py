import contextlib
import io
import json
import unittest
from unittest import mock

from fixture_gate import GateError, sample
from store_preview import StorePreview, main, rehearse


class StorePreviewTests(unittest.TestCase):
    def test_search_and_cancel_leave_every_record_unchanged(self):
        with mock.patch("socket.socket", side_effect=AssertionError("unexpected socket")), \
                mock.patch("subprocess.Popen", side_effect=AssertionError("unexpected process")):
            preview = StorePreview()
            before = preview.snapshot()
            result = preview.search("  GALLERY ")
            self.assertEqual(result["device_qa"], "not_run")
            self.assertEqual([row["id"] for row in result["data"]], ["agy-test-store-gallery"])
            preview.select(result["view"], "agy-test-store-gallery")
            preview.cancel()
            with self.assertRaisesRegex(GateError, "no current"):
                preview.record_dummy_shortcut(result["view"])
            self.assertEqual(preview.search("")["data"], [])
            self.assertEqual(preview.snapshot(), before)

    def test_view_and_exact_selection_not_just_prefix(self):
        preview = StorePreview()
        before = preview.snapshot()
        first = preview.search("gallery")
        preview.select(first["view"], "agy-test-store-gallery")
        second = preview.search("notes")
        preview.select(second["view"], "agy-test-store-notes")
        for view, app in ((first["view"], "agy-test-store-notes"),
                          (second["view"], "agy-test-store-gallery"),
                          (second["view"], "agy-test-store-unknown"),
                          (second["view"], [])):
            with self.subTest(view=view, app=app), self.assertRaises(GateError):
                preview.select(view, app)
        with self.assertRaisesRegex(GateError, "no current"):
            preview.record_dummy_shortcut(second["view"])
        self.assertEqual(preview.snapshot(), before)

    def _with_shortcut(self):
        preview = StorePreview()
        before = preview.snapshot()
        result = preview.search("invalid.agytest.gallery")
        preview.select(result["view"], "agy-test-store-gallery")
        receipt = preview.record_dummy_shortcut(result["view"])
        return preview, before, result, receipt

    def test_only_one_nonlaunchable_record_added_then_exactly_removed(self):
        preview, before, result, receipt = self._with_shortcut()
        during = preview.snapshot()
        self.assertIs(receipt["launchable"], False)
        self.assertEqual(receipt["argv"], [])
        self.assertEqual(during["state.json"], before["state.json"])
        self.assertEqual(during["shortcuts.json"], [*before["shortcuts.json"], receipt])
        with self.assertRaises(GateError):
            preview.record_dummy_shortcut(result["view"])
        returned_id = receipt["id"]
        receipt["id"] = "untrusted caller edit"  # Cannot change the owned copy.
        self.assertEqual(preview.cleanup(), returned_id)
        self.assertEqual(preview.snapshot(), before)
        self.assertIsNone(preview.cleanup())

    def test_nonempty_or_unverified_queue_blocks_first_open(self):
        for tasks in ([{"id": "agy-test-task-stale"}], None):
            with self.subTest(tasks=tasks):
                seed = sample()
                seed["state"]["store"]["tasks"] = tasks
                with mock.patch("store_preview.sample", return_value=seed):
                    with self.assertRaisesRegex(GateError, "not known empty"):
                        StorePreview()

    def test_cleanup_fails_closed_on_changed_or_unknown_shortcut(self):
        for added in (False, True):
            with self.subTest(added=added):
                preview, _, _, _ = self._with_shortcut()
                rows = preview._records["shortcuts.json"]
                if added:
                    rows.append({**rows[-1], "id": "agy-test-foreign", "origin": "user-fixture"})
                else:
                    rows[-1]["name"] = "outside edit"
                changed = preview.snapshot()
                with self.assertRaisesRegex(GateError, "snapshot changed"):
                    preview.cleanup()
                self.assertEqual(preview.snapshot(), changed)

    def test_cleanup_does_not_touch_a_new_task(self):
        preview, _, _, _ = self._with_shortcut()
        preview._records["state.json"]["store"]["tasks"].append({"id": "agy-test-task-stale"})
        changed = preview.snapshot()
        with self.assertRaisesRegex(GateError, "not known empty"):
            preview.cleanup()
        self.assertEqual(preview.snapshot(), changed)

    def test_shortcut_id_collision_does_not_overwrite(self):
        seed = sample()
        seed["shortcuts"].append({
            **seed["shortcuts"][-1], "id": "agy-test-shortcut-store-preview",
        })
        with mock.patch("store_preview.sample", return_value=seed):
            preview = StorePreview()
        before = preview.snapshot()
        result = preview.search("gallery")
        preview.select(result["view"], "agy-test-store-gallery")
        with self.assertRaisesRegex(GateError, "already exists"):
            preview.record_dummy_shortcut(result["view"])
        self.assertEqual(preview.snapshot(), before)

    def test_entry_point_only_reports_rehearsal_and_blocks_on_error(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(main(), 0)
        self.assertEqual(json.loads(out.getvalue()), rehearse())
        self.assertEqual(json.loads(out.getvalue())["device_qa"], "not_run")
        out = io.StringIO()
        with contextlib.redirect_stdout(out), mock.patch(
            "store_preview.rehearse", side_effect=GateError("synthetic blocker"),
        ):
            self.assertEqual(main(), 2)
        self.assertEqual(json.loads(out.getvalue())["blocked"], "synthetic blocker")


if __name__ == "__main__":
    unittest.main()
