"""Synthetic Wayland protocol traces; never launch a game or compositor."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

from vela_present_observer import MAX_BYTES, Blocked, observe


HEAD = ("[ 10.000] -> wl_compositor@1.create_surface(new id wl_surface@9)\n"
        "[ 10.100] wp_presentation#4.clock_id(1)\n")
ARGS = dict(surface=9, presentation=4, output=3)


def frame(fid, second, *, seq=None, surface=9, output=3, flags=7, terminal=True, discarded=False):
    data = (f"[11.125] -> wl_surface@{surface}.attach(wl_buffer@27, 0, 0)\n"
            f"[11.125] -> wp_presentation@4.feedback(wl_surface@{surface}, new id wp_presentation_feedback@{fid})\n"
            f"[11.126] -> wl_surface@{surface}.commit()\n")
    if terminal:
        if discarded:
            data += f"[11.130] wp_presentation_feedback@{fid}.discarded()\n"
        else:
            data += (f"[11.130] wp_presentation_feedback@{fid}.sync_output(wl_output@{output})\n"
                     f"[11.130] wp_presentation_feedback@{fid}.presented(0, {second}, 0, 16666667, 0, "
                     f"{second * 60 if seq is None else seq}, {flags})\n")
    return data


class ObserverTests(unittest.TestCase):
    def observations(self, text):
        return observe(text.encode(), **ARGS)

    def valid(self):
        return HEAD + frame(20, 8) + frame(21, 9) + frame(22, 10)

    def test_counts_selected_surface_not_other_or_discarded(self):
        got = self.observations(HEAD + frame(50, 8, surface=10) + frame(20, 8)
                                + frame(21, 8, discarded=True) + frame(22, 9)
                                + frame(23, 10))
        self.assertEqual(got["target_surface_commits"], 4)
        self.assertEqual(got["target_hardware_presentations"], 3)
        self.assertEqual(got["target_discarded"], 1)
        self.assertEqual(got["window_ns"], 2_000_000_000)
        self.assertIsNone(got["target_generated_frames_presented"])
        self.assertEqual(got["p09a09"], "BLOCKED")

    def test_same_feedback_id_only_after_delete(self):
        first = HEAD + frame(20, 8)
        with self.assertRaisesRegex(Blocked, "feedback_id_live"):
            self.observations(first + frame(20, 9) + frame(22, 10))
        got = self.observations(first + "wl_display@1.delete_id(20)\n"
                                + frame(20, 9) + frame(22, 10))
        self.assertEqual(got["target_hardware_presentations"], 3)

    def test_wrong_output_or_lack_of_hardware_clock(self):
        for kwargs, reason in ((dict(output=5), "output_not_unambiguous"),
                               (dict(flags=5), "not_hardware_feedback"),
                               (dict(flags=3), "not_hardware_feedback")):
            with self.subTest(kwargs=kwargs), self.assertRaisesRegex(Blocked, reason):
                self.observations(HEAD + frame(20, 8, **kwargs))

    def test_duplicate_or_regressing_presentation(self):
        for seq in (480, 479):
            with self.subTest(sequence=seq), self.assertRaisesRegex(Blocked, "duplicate_or_reordered"):
                self.observations(HEAD + frame(20, 8) + frame(21, 9, seq=seq))

    def test_truncated_or_missing_feedback_blocks(self):
        with self.assertRaisesRegex(Blocked, "trace_not_drained"):
            self.observations(self.valid() + frame(23, 10, terminal=False))
        with self.assertRaisesRegex(Blocked, "unobserved_target_commit"):
            self.observations(self.valid() + "-> wl_surface@9.attach(wl_buffer@27, 0, 0)\n"
                              "-> wl_surface@9.commit()\n")
        with self.assertRaisesRegex(Blocked, "feedback_deleted_before_resolution"):
            self.observations(self.valid() + frame(23, 10, terminal=False)
                              + "wl_display@1.delete_id(23)\n")

    def test_distinguishes_initialization_from_measured_commits(self):
        got = self.observations(HEAD + "-> wl_surface@9.commit()\n" +
                                frame(20, 8) + frame(21, 9) + frame(22, 10))
        self.assertEqual(got["target_surface_commits"], 3)

    def test_feedback_must_follow_commit_with_attached_buffer(self):
        sample = frame(20, 8)
        with self.assertRaisesRegex(Blocked, "feedback_outside_commit"):
            self.observations(HEAD + sample.replace("-> wl_surface@9.commit()\n", ""))
        with self.assertRaisesRegex(Blocked, "unobserved_target_commit"):
            self.observations(HEAD + sample[sample.index("\n") + 1:])

    def test_clock_surface_and_output_epoch_are_not_interchangeable(self):
        alternatives = ((self.valid().replace("clock_id(1)", "clock_id(0)"), "clock"),
                        (self.valid().replace("new id wl_surface@9", "new id wl_surface@99"),
                         "unbound_feedback_request"),
                        (self.valid() + "-> wl_surface@9.destroy()\n", "surface_epoch_changed"),
                        (self.valid() + "wl_display@1.delete_id(3)\n", "object_epoch_changed"))
        for data, reason in alternatives:
            with self.subTest(reason=reason), self.assertRaisesRegex(Blocked, reason):
                self.observations(data)

    def test_output_fps_vblank_probe_and_bare_feedback_are_not_evidence(self):
        for data in ('{"shownFps":119.2,"total_jobs":22560}',
                     'odin-scanout-flip stream=7 drm=42 wayland=true',
                     'wp_presentation_feedback@20.presented(0, 8, 0, 16666667, 0, 480, 7)',
                     HEAD + frame(20, 8, surface=10) + frame(21, 9, surface=10)):
            with self.subTest(data=data), self.assertRaisesRegex(Blocked, "target_feedback_not_observed"):
                self.observations(data.rstrip("\n") + "\n")

    def test_malformed_relevant_event_and_truncated_tail(self):
        with self.assertRaisesRegex(Blocked, "malformed_target_event"):
            self.observations(self.valid() + "-> wl_surface@9.attach(wl_buffer@27\n")
        with self.assertRaisesRegex(Blocked, "trace_line_truncated"):
            self.observations(self.valid() + "wp_presentation_feedback@22.")
        with self.assertRaisesRegex(Blocked, "object_ids_not_distinct"):
            observe(self.valid().encode(), surface=9, presentation=9, output=3)

    def test_short_or_sparse_windows_block(self):
        with self.assertRaisesRegex(Blocked, "insufficient_target_feedback"):
            self.observations(HEAD + frame(20, 8) + frame(21, 9))
        with self.assertRaisesRegex(Blocked, "present_window_gap"):
            self.observations(HEAD + frame(20, 8) + frame(21, 10) + frame(22, 11))

    def test_bounds_and_cli_omit_raw_data(self):
        with self.assertRaisesRegex(Blocked, "trace_size"):
            observe(b"x" * (MAX_BYTES + 1), **ARGS)
        cli = [sys.executable, "-B", str(Path(__file__).with_name("vela_present_observer.py")),
               "--surface", "9", "--presentation", "4", "--output", "3"]
        for data, code, status in ((self.valid(), 0, "TIMING_ONLY"),
                                   ("private input; no feedback", 2, "BLOCKED")):
            with self.subTest(code=code):
                proc = subprocess.run(cli, input=data.encode(), capture_output=True, check=False)
                self.assertEqual(proc.returncode, code)
                self.assertNotIn(b"private input", proc.stdout)
                got = json.loads(proc.stdout)
                self.assertEqual(got["status"], status)
                self.assertIsNone(got["target_generated_frames_presented"])


if __name__ == "__main__":
    unittest.main()
