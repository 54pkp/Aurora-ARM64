"""W05.05 tests: only fabricated frame brackets, never contact or device input."""
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

import odin3_w0505_camera_review as qa


def packet(provenance="synthetic"):
    plan = dict(schema=1, feature="W05.05", trials=20, timeout_ms=500,
                build="1" * 40, workload="home_focus", output="internal_panel",
                resolution=[1920, 1080], refresh_mhz=120000, direct_scanout=False,
                frame_interpolation=False)
    clip = b"not a real video: synthetic fixture"
    raw = json.dumps(plan).encode()
    obs = dict(schema=1, provenance=provenance, plan_sha256=hashlib.sha256(raw).hexdigest(),
               clip_bytes=len(clip), clip_sha256=hashlib.sha256(clip).hexdigest(),
               camera=dict(fps_milli=240000, timebase_ppm=100, alignment_uncertainty_us=100,
                           calibration_sha256="2"*64, frame_count=10000,
                           constant_rate_no_drops=True, single_continuous=True,
                           original_not_interpolated=True, physical_contact_marker=True,
                           same_frame_panel_light=True),
               conditions={**{k: plan[k] for k in ("build", "workload", "output", "resolution",
                            "refresh_mhz", "direct_scanout", "frame_interpolation")},
                            "unchanged_setup": True, "all_attempts_annotated": True},
               attempts=[])
    for i in range(20):
        start = i*200
        obs["attempts"].append(dict(id=i+1, window_first=start, window_last=start+190,
            contact_before=start+9, contact_first=start+10, display_before=start+13,
            display_first=start+14))
    return raw, obs, clip


def check(raw, obs, clip):
    return qa.review(raw, json.dumps(obs).encode(), clip_bytes=len(clip),
                     clip_sha256=hashlib.sha256(clip).hexdigest())


class CameraReview(unittest.TestCase):
    def test_synthetic_bounds_not_acceptance(self):
        r = check(*packet())
        self.assertEqual(r["status"], "SYNTHETIC_ONLY")
        self.assertEqual(r["acceptance"], "BLOCKED")
        self.assertEqual(r["bounded_trials"], 20)
        # Four camera frames apart at calibrated 240fps; include +/- one
        # frame and alignment. Round lower down, upper up.
        self.assertEqual(r["interval_ms"]["p95"], [12.398, 20.936])
        self.assertEqual(r["interval_ms"]["p100"], r["interval_ms"]["p95"])

    def test_physical_declaration_still_requires_manual_verification(self):
        r = check(*packet("physical_camera"))
        self.assertEqual(r["status"], "ANNOTATION_REVIEW")
        self.assertEqual(r["acceptance"], "BLOCKED")
        self.assertIn("original_camera_and_frame_annotations", r["manual_review"])

    def test_same_frame_clamps_lower(self):
        raw, obs, clip = packet()
        for a in obs["attempts"]:
            a.update(display_first=a["contact_first"], display_before=a["contact_before"])
        self.assertEqual(check(raw, obs, clip)["interval_ms"]["p50"], [0, 4.268])

    def test_nearest_rank_and_conservative_bounds(self):
        raw, obs, clip = packet()
        obs["attempts"][-1]["display_first"] += 10
        obs["attempts"][-1]["display_before"] += 10
        stats = check(raw, obs, clip)["interval_ms"]
        self.assertEqual(stats["p95"], stats["p50"])
        self.assertGreater(stats["p99"][1], stats["p95"][1])

    def test_camera_flags_required_and_not_bool_coercion(self):
        for key, val in (("physical_contact_marker", False), ("same_frame_panel_light", 1),
                         ("single_continuous", False), ("constant_rate_no_drops", False),
                         ("original_not_interpolated", False), ("fps_milli", 60000),
                         ("timebase_ppm", 0), ("alignment_uncertainty_us", True)):
            with self.subTest(key=key):
                raw, obs, clip = packet()
                obs["camera"][key] = val
                with self.assertRaises(qa.Blocked):
                    check(raw, obs, clip)

    def test_proxy_rejected(self):
        raw, obs, clip = packet()
        obs["provenance"] = "wp_presentation"
        with self.assertRaisesRegex(qa.Blocked, "physical_camera_required"):
            check(raw, obs, clip)
        raw, obs, clip = packet()
        obs["input_to_photon_ms"] = 5
        with self.assertRaisesRegex(qa.Blocked, "observation_fields"):
            check(raw, obs, clip)

    def test_mismatched_plan_clip_and_display(self):
        for k, v in (("plan_sha256", "3"*64), ("clip_sha256", "3"*64),
                     ("clip_bytes", 5)):
            with self.subTest(k=k):
                raw, obs, clip = packet()
                obs[k] = v
                with self.assertRaises(qa.Blocked):
                    check(raw, obs, clip)
        raw, obs, clip = packet()
        with self.assertRaisesRegex(qa.Blocked, "clip_mismatch"):
            check(raw, obs, clip[:-1])
        for k, v in (("direct_scanout", 0), ("output", "external_monitor"),
                     ("resolution", [1080, 1920]), ("frame_interpolation", True),
                     ("all_attempts_annotated", False), ("refresh_mhz", 60000)):
            raw, obs, clip = packet()
            obs["conditions"][k] = v
            with self.subTest(k=k), self.assertRaises(qa.Blocked):
                check(raw, obs, clip)

    def test_missing_repeated_and_overlap(self):
        for change in ("missing", "repeated", "overlap", "outside_clip"):
            raw, obs, clip = packet()
            if change == "missing":
                obs["attempts"].pop()
            if change == "repeated":
                obs["attempts"][1]["id"] = 1
            if change == "overlap":
                obs["attempts"][1]["window_first"] = 150
            if change == "outside_clip":
                obs["attempts"][-1]["window_last"] = 10000
            with self.subTest(change=change), self.assertRaises(qa.Blocked):
                check(raw, obs, clip)

    def test_nonconsecutive_and_precontact(self):
        for change in (dict(contact_first=11), dict(display_before=12),
                       dict(display_first=8, display_before=7), dict(contact_first=True)):
            raw, obs, clip = packet()
            obs["attempts"][0].update(change)
            with self.subTest(change=change), self.assertRaises(qa.Blocked):
                check(raw, obs, clip)

    def test_miss_retained_no_percentiles(self):
        raw, obs, clip = packet()
        obs["attempts"][0].update(display_first=None, display_before=None)
        r = check(raw, obs, clip)
        self.assertEqual(r["status"], "INCOMPLETE_TRIALS")
        self.assertEqual(r["missed_or_uncertain"], 1)
        self.assertIsNone(r["interval_ms"])
        obs["attempts"][0]["window_last"] = 100
        with self.assertRaisesRegex(qa.Blocked, "miss_window_short"):
            check(raw, obs, clip)

    def test_response_uncertain_at_cutoff(self):
        raw, obs, clip = packet()
        a = obs["attempts"][0]
        a.update(display_first=a["contact_first"]+120, display_before=a["contact_first"]+119)
        r = check(raw, obs, clip)
        self.assertEqual(r["status"], "INCOMPLETE_TRIALS")
        self.assertIsNone(r["interval_ms"])

    def test_bad_json(self):
        for raw in (b'{"a":1,"a":2}', b'{"a":NaN}', b'\xff', b'[', b'{"a":' + b"9"*5000 + b"}"):
            with self.subTest(raw=raw), self.assertRaises(qa.Blocked):
                qa.parse(raw)

    def test_cli_reads_only_explicit_files_and_no_writes(self):
        # The actual CLI entry point using synthetic data, in an isolated
        # temp directory beneath this test's worktree.
        raw, obs, clip = packet()
        with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parent) as folder:
            p, o, c = [Path(folder)/name for name in ("plan.json", "notes.json", "clip.mp4")]
            p.write_bytes(raw)
            o.write_bytes(json.dumps(obs).encode())
            c.write_bytes(clip)
            original = {x: x.read_bytes() for x in (p,o,c)}
            out = io.StringIO()
            with redirect_stdout(out):
                rc = qa.main(["--plan", str(p), "--observations", str(o), "--clip", str(c)])
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out.getvalue())["status"], "SYNTHETIC_ONLY")
            self.assertEqual({x: x.read_bytes() for x in (p,o,c)}, original)
            self.assertEqual(set(Path(folder).iterdir()), set(original))
            # Changed raw media must not be accepted.
            c.write_bytes(clip + b"x")
            out = io.StringIO()
            with redirect_stdout(out):
                rc = qa.main(["--plan", str(p), "--observations", str(o), "--clip", str(c)])
            self.assertEqual(rc, 2)
            self.assertIn(json.loads(out.getvalue())["reason"], ("clip_mismatch", "file_changed"))

    def test_no_capture_or_commands_from_cli(self):
        out = io.StringIO()
        with patch.object(qa, "integrity", side_effect=OSError("private file path")), redirect_stdout(out):
            rc = qa.main(["--plan", "p.json", "--observations", "o.json", "--clip", "c.mp4"])
        self.assertEqual(rc, 2)
        self.assertNotIn("private file path", out.getvalue())


if __name__ == "__main__":
    unittest.main()
