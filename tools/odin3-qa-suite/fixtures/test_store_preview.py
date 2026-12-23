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

    def _selected_notes(self, preview):
        view = preview.search("invalid.agytest.notes")["view"]
        preview.select(view, "agy-test-store-notes")
        return view

    def test_failed_search_invalidates_previous_manual_selection(self):
        preview = StorePreview()
        before = preview.snapshot()
        view = self._selected_notes(preview)
        with self.assertRaisesRegex(GateError, "invalid synthetic search"):
            preview.search(None)
        with self.assertRaisesRegex(GateError, "no current"):
            preview.begin_dummy_install(view, "1.0.0")
        with self.assertRaises(GateError):
            preview.select(view, "agy-test-store-notes")
        self.assertEqual(preview.snapshot(), before)

    def test_exact_selection_version_and_view_bind_the_mock_import(self):
        preview = StorePreview()
        before = preview.snapshot()
        view = self._selected_notes(preview)
        with self.assertRaisesRegex(GateError, "catalog version"):
            preview.begin_dummy_install(view, "2.0.0")
        with self.assertRaisesRegex(GateError, "no current"):
            preview.begin_dummy_install(view, "1.0.0")
        preview.select(view, "agy-test-store-notes")
        with self.assertRaisesRegex(GateError, "settled installed"):
            preview.record_dummy_shortcut(view)
        other = StorePreview()
        other_view = self._selected_notes(other)
        with self.assertRaisesRegex(GateError, "no current"):
            preview.begin_dummy_install(other_view, "1.0.0")
        self.assertEqual(preview.snapshot(), before)

    def test_cancel_and_failure_require_new_explicit_install_attempt(self):
        preview = StorePreview()
        before = preview.snapshot()
        view = self._selected_notes(preview)
        previous_ids = set()
        for outcome in ("cancelled", "failed"):
            preview.select(view, "agy-test-store-notes")
            pending = preview.begin_dummy_install(view, "1.0.0")
            self.assertNotIn(pending["id"], previous_ids)
            previous_ids.add(pending["id"])
            self.assertEqual(preview.snapshot()["state.json"]["store"]["installed"],
                             before["state.json"]["store"]["installed"])
            with self.assertRaisesRegex(GateError, "pending synthetic"):
                preview.cleanup()
            self.assertEqual(preview.settle_dummy_install(pending["id"], outcome)["outcome"], outcome)
            with self.assertRaisesRegex(GateError, "matching pending"):
                preview.settle_dummy_install(pending["id"], "success")
            with self.assertRaisesRegex(GateError, "no current"):
                preview.begin_dummy_install(view, "1.0.0")
            self.assertEqual(preview.snapshot(), before)

    def test_only_target_is_installed_and_inert_session_roundtrips(self):
        with mock.patch("socket.socket", side_effect=AssertionError("unexpected socket")), \
                mock.patch("subprocess.Popen", side_effect=AssertionError("unexpected process")):
            preview = StorePreview()
            before = preview.snapshot()
            view = self._selected_notes(preview)
            task = preview.begin_dummy_install(view, "1.0.0")
            with self.assertRaisesRegex(GateError, "matching pending"):
                preview.settle_dummy_install("agy-test-store-foreign-task", "success")
            preview.settle_dummy_install(task["id"], "success")
            after_install = preview.snapshot()
            expected = {**before["state.json"]["store"]["installed"], "agy-test-store-notes": "1.0.0"}
            self.assertEqual(after_install["state.json"]["store"], {"installed": expected, "tasks": []})
            self.assertEqual(after_install["shortcuts.json"], before["shortcuts.json"])
            self.assertEqual(after_install["catalog.json"], before["catalog.json"])
            for other in ("wine", "emulation"):
                self.assertEqual(after_install["state.json"][other], before["state.json"][other])

            preview.select(view, "agy-test-store-notes")
            shortcut = preview.record_dummy_shortcut(view)
            self.assertIs(shortcut["launchable"], False)
            self.assertEqual(shortcut["argv"], [])
            self.assertEqual(shortcut["name"], "AGY QA Notes")
            self.assertEqual(shortcut["icon"], "agy-test-icon-notes")
            during = preview.snapshot()
            self.assertEqual(during["shortcuts.json"], [*before["shortcuts.json"], shortcut])
            with self.assertRaisesRegex(GateError, "owned synthetic"):
                preview.start_dummy_session("agy-test-shortcut-gallery-user")
            session = preview.start_dummy_session(shortcut["receipt"])
            self.assertEqual(session["app"], "agy-test-store-notes")
            self.assertEqual(session["state"], "simulated_active")
            with self.assertRaisesRegex(GateError, "active session"):
                preview.cleanup()
            with self.assertRaisesRegex(GateError, "matching active"):
                preview.stop_dummy_session("agy-test-store-foreign-session")
            self.assertEqual(preview.stop_dummy_session(session["id"])["state"], "simulated_stopped")
            with self.assertRaisesRegex(GateError, "matching active"):
                preview.stop_dummy_session(session["id"])
            self.assertEqual(preview.snapshot(), during)
            self.assertEqual(preview.cleanup(), shortcut["id"])
            self.assertEqual(preview.snapshot(), before)
            with self.assertRaises(GateError):
                preview.start_dummy_session(shortcut["receipt"])

    def test_synthetic_install_cleanup_refuses_outside_state_drift(self):
        preview = StorePreview()
        task = preview.begin_dummy_install(self._selected_notes(preview), "1.0.0")
        preview.settle_dummy_install(task["id"], "success")
        preview._records["state.json"]["store"]["installed"]["agy-test-store-gallery"] = "2.0.0"
        changed = preview.snapshot()
        with self.assertRaisesRegex(GateError, "snapshot changed"):
            preview.cleanup()
        self.assertEqual(preview.snapshot(), changed)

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
