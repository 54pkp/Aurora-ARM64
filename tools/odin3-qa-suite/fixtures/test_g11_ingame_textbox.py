"""Comprehensive offline unittest suite for G11.01/.02 True In-Game Textbox probe."""

import contextlib
from dataclasses import replace
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

import g11_ingame_textbox as g11


class PositiveTextboxProbeTests(unittest.TestCase):
    """Positive G11.01/.02 cases: naming box, chat box, save-slot input box."""

    def test_naming_box_g1101_dual_evidence_pass(self):
        bundle = g11.build_synthetic_naming_box_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertTrue(verdict.passed)
        self.assertEqual(verdict.verdict, "pass")
        self.assertEqual(verdict.row, "G11.01")
        self.assertEqual(verdict.classification, "naming_box")
        self.assertTrue(verdict.is_genuine_textbox)
        self.assertEqual(verdict.diagnostic_codes, ())
        self.assertEqual(verdict.evidence_mode, "sandbox_offline")
        self.assertEqual(verdict.device_qa, "not_run")

        summary = verdict.checks["dual_evidence_summary"]
        self.assertTrue(all(summary.values()))
        self.assertEqual(verdict.checks["en_commit"]["game_received_text"], "Hero01")
        self.assertEqual(verdict.checks["cjk_commit"]["game_received_text"], "勇者测试")
        self.assertEqual(verdict.checks["b_cancel"]["observed_text_after_cancel"], "勇者Hero01")

    def test_chat_box_g1102_dual_evidence_pass(self):
        bundle = g11.build_synthetic_chat_box_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertTrue(verdict.passed)
        self.assertEqual(verdict.verdict, "pass")
        self.assertEqual(verdict.row, "G11.02")
        self.assertEqual(verdict.classification, "chat_box")
        self.assertTrue(verdict.is_genuine_textbox)
        self.assertEqual(verdict.diagnostic_codes, ())
        self.assertEqual(verdict.checks["en_commit"]["game_receipt_source"], "game_chat_log")
        self.assertEqual(verdict.checks["cjk_commit"]["game_received_text"], "集合推进")
        self.assertEqual(verdict.checks["b_cancel"]["observed_text_after_cancel"], "队伍准备")

    def test_save_slot_name_g1101_dual_evidence_pass(self):
        bundle = g11.build_synthetic_save_slot_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertTrue(verdict.passed)
        self.assertEqual(verdict.verdict, "pass")
        self.assertEqual(verdict.row, "G11.01")
        self.assertEqual(verdict.classification, "save_slot_name")
        self.assertTrue(verdict.is_genuine_textbox)
        self.assertEqual(verdict.diagnostic_codes, ())
        self.assertEqual(verdict.checks["en_commit"]["game_receipt_source"], "game_save_slot_meta")
        self.assertEqual(verdict.checks["cjk_commit"]["game_received_text"], "第一章存档")
        self.assertEqual(verdict.checks["b_cancel"]["observed_text_after_cancel"], "SlotA-01")

    def test_screen_name_auto_classification_when_declared_kind_unknown(self):
        naming = g11.build_synthetic_naming_box_bundle()
        naming_inferred = replace(naming, context=replace(naming.context, declared_kind="unknown"))
        v_naming = g11.evaluate_probe(naming_inferred)
        self.assertTrue(v_naming.passed)
        self.assertEqual(v_naming.classification, "naming_box")

        chat = g11.build_synthetic_chat_box_bundle()
        chat_inferred = replace(chat, context=replace(chat.context, declared_kind="unknown"))
        v_chat = g11.evaluate_probe(chat_inferred)
        self.assertTrue(v_chat.passed)
        self.assertEqual(v_chat.classification, "chat_box")

        slot = g11.build_synthetic_save_slot_bundle()
        slot_inferred = replace(slot, context=replace(slot.context, declared_kind="unknown"))
        v_slot = g11.evaluate_probe(slot_inferred)
        self.assertTrue(v_slot.passed)
        self.assertEqual(v_slot.classification, "save_slot_name")

    def test_json_roundtrip_ppm_and_structured_log_parsers(self):
        bundle = g11.build_synthetic_naming_box_bundle()
        encoded = json.dumps(bundle.to_dict())
        verdict = g11.evaluate_probe(json.loads(encoded), evidence_mode="real_ui_observed")
        self.assertTrue(verdict.passed)
        self.assertEqual(verdict.evidence_mode, "real_ui_observed")
        self.assertEqual(verdict.device_qa, "observed")

        frame = bundle.en_commit.after_frame
        ppm = frame.to_ppm()
        restored = g11.parse_ppm_frame(ppm)
        self.assertEqual((restored.width, restored.height), (frame.width, frame.height))
        self.assertEqual(restored.sha256(), frame.sha256())

        lines = [
            'ts_ms=1320 channel=overlay source=aurora_osk event_type=ime_commit app_id=990101 pid=41001 text="Hero01" submitted=true request_id=7',
            json.dumps({
                "ts_ms": 1360,
                "channel": "game",
                "source": "steamworks_get_entered_text",
                "event_type": "game_text_received",
                "app_id": 990101,
                "pid": 41001,
                "text": "勇者测试",
                "submitted": True,
                "request_id": 7,
            }),
        ]
        events = g11.parse_structured_log_lines(lines)
        self.assertEqual(len(events), 2)
        self.assertEqual(events[0].text, "Hero01")
        self.assertTrue(events[0].submitted)
        self.assertEqual(events[1].text, "勇者测试")
        self.assertEqual(events[1].source, "steamworks_get_entered_text")


class AntiFalsePositiveClassificationTests(unittest.TestCase):
    """Negative tests for Stone Story RPG title screen, placeholders, and non-input screens."""

    def test_stone_story_rpg_title_screen_rejected_never_soft_passes(self):
        bundle = g11.build_stone_story_title_screen_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertFalse(verdict.passed)
        self.assertEqual(verdict.verdict, "fail")
        self.assertEqual(verdict.classification, "title_screen")
        self.assertFalse(verdict.is_genuine_textbox)
        self.assertIn("stone_story_title_screen_false_positive_blocked", verdict.diagnostic_codes)
        self.assertIn("no_ingame_textbox", verdict.diagnostic_codes)
        self.assertIn("non_input_screen_rejected", verdict.diagnostic_codes)
        self.assertIn("manual_osk_without_textbox_sink", verdict.diagnostic_codes)
        self.assertIn("overlay_only_commit_rejected", verdict.diagnostic_codes)
        self.assertIn("missing_game_side_receipt", verdict.diagnostic_codes)

    def test_stone_story_rpg_title_screen_spoofed_as_naming_box_still_rejected(self):
        # Even if a faulty harness claims declared_kind="naming_box" and editable=True
        # on Stone Story RPG's title_screen with animated blinking pixels, fail closed.
        base = g11.build_synthetic_naming_box_bundle()
        f0 = g11.render_title_screen_frame(title=g11.STONE_STORY_TITLE, frame_tick=0)
        f1 = g11.render_title_screen_frame(title=g11.STONE_STORY_TITLE, frame_tick=1)
        spoofed_ctx = replace(
            base.context,
            app_id=g11.STONE_STORY_APP_ID,
            game_title=g11.STONE_STORY_TITLE,
            screen_name="title_screen",
            declared_kind="naming_box",
            sink_kind="steamworks_modal",
            editable=True,
            focus_active=True,
        )
        spoofed = replace(
            base,
            context=spoofed_ctx,
            en_commit=replace(base.en_commit, before_frame=f0, after_frame=f1),
        )
        verdict = g11.evaluate_probe(spoofed)

        self.assertFalse(verdict.passed)
        self.assertEqual(verdict.classification, "title_screen")
        self.assertFalse(verdict.is_genuine_textbox)
        self.assertIn("stone_story_title_screen_false_positive_blocked", verdict.diagnostic_codes)
        self.assertIn("non_input_screen_rejected", verdict.diagnostic_codes)
        self.assertIn("no_ingame_textbox", verdict.diagnostic_codes)

    def test_empty_placeholder_box_rejected(self):
        bundle = g11.build_empty_placeholder_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertFalse(verdict.passed)
        self.assertEqual(verdict.classification, "empty_placeholder")
        self.assertFalse(verdict.is_genuine_textbox)
        self.assertIn("empty_placeholder_rejected", verdict.diagnostic_codes)
        self.assertIn("no_ingame_textbox", verdict.diagnostic_codes)
        self.assertIn("pixel_roi_blank_after_commit", verdict.diagnostic_codes)

    def test_static_splash_screen_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        splash_ctx = replace(
            base.context,
            screen_name="static_splash_intro",
            declared_kind="static_splash",
            sink_kind="none",
            editable=False,
            focus_active=False,
        )
        verdict = g11.evaluate_probe(replace(base, context=splash_ctx))

        self.assertFalse(verdict.passed)
        self.assertEqual(verdict.classification, "static_splash")
        self.assertIn("non_input_screen_rejected", verdict.diagnostic_codes)
        self.assertIn("no_ingame_textbox", verdict.diagnostic_codes)

    def test_non_game_owner_aurora_store_ui_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        store_ctx = replace(base.context, owner_process="decky_store")
        verdict = g11.evaluate_probe(replace(base, context=store_ctx))

        self.assertFalse(verdict.passed)
        self.assertIn("not_game_owned_textbox", verdict.diagnostic_codes)
        self.assertIn("no_ingame_textbox", verdict.diagnostic_codes)

    def test_row_and_textbox_kind_mismatch_rejected(self):
        chat = g11.build_synthetic_chat_box_bundle()
        wrong_row = replace(chat, context=replace(chat.context, row="G11.01"))
        verdict = g11.evaluate_probe(wrong_row)
        self.assertFalse(verdict.passed)
        self.assertIn("row_textbox_kind_mismatch", verdict.diagnostic_codes)

        naming = g11.build_synthetic_naming_box_bundle()
        wrong_row_2 = replace(naming, context=replace(naming.context, row="G11.02"))
        verdict_2 = g11.evaluate_probe(wrong_row_2)
        self.assertFalse(verdict_2.passed)
        self.assertIn("row_textbox_kind_mismatch", verdict_2.diagnostic_codes)

    def test_roi_overlapping_osk_overlay_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        overlapping_osk = g11.RoiRect(30, 40, 260, 120)
        bad_ctx = replace(base.context, osk_overlay_roi=overlapping_osk)
        verdict = g11.evaluate_probe(replace(base, context=bad_ctx))

        self.assertFalse(verdict.passed)
        self.assertIn("roi_overlaps_osk_overlay", verdict.diagnostic_codes)


class DualEvidenceGameReceiptAndPixelTests(unittest.TestCase):
    """Negative tests for overlay-only commits, fake logs, and receipt correlation."""

    def test_overlay_only_commit_without_game_receipt_rejected(self):
        bundle = g11.build_overlay_only_commit_bundle()
        verdict = g11.evaluate_probe(bundle)

        self.assertFalse(verdict.passed)
        self.assertTrue(verdict.is_genuine_textbox)
        self.assertIn("overlay_only_commit_rejected", verdict.diagnostic_codes)
        self.assertIn("missing_game_side_receipt", verdict.diagnostic_codes)
        self.assertTrue(verdict.checks["en_commit"]["visual_ok"])
        self.assertFalse(verdict.checks["en_commit"]["game_receipt_ok"])

    def test_spoofed_overlay_source_inside_game_events_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        spoofed_ev = replace(base.en_commit.game_events[0], source="aurora_osk")
        bad = replace(base, en_commit=replace(base.en_commit, game_events=(spoofed_ev,)))
        verdict = g11.evaluate_probe(bad)

        self.assertFalse(verdict.passed)
        self.assertIn("overlay_only_commit_rejected", verdict.diagnostic_codes)
        self.assertIn("missing_game_side_receipt", verdict.diagnostic_codes)

    def test_receipt_pid_and_request_id_and_timestamp_mismatch_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()

        wrong_pid = replace(base.en_commit.game_events[0], pid=99999)
        v_pid = g11.evaluate_probe(replace(base, en_commit=replace(base.en_commit, game_events=(wrong_pid,))))
        self.assertFalse(v_pid.passed)
        self.assertIn("receipt_process_mismatch", v_pid.diagnostic_codes)

        wrong_req = replace(base.en_commit.game_events[0], request_id=888)
        v_req = g11.evaluate_probe(replace(base, en_commit=replace(base.en_commit, game_events=(wrong_req,))))
        self.assertFalse(v_req.passed)
        self.assertIn("receipt_request_id_mismatch", v_req.diagnostic_codes)

        early_ts = replace(base.en_commit.game_events[0], ts_ms=500)
        v_ts = g11.evaluate_probe(replace(base, en_commit=replace(base.en_commit, game_events=(early_ts,))))
        self.assertFalse(v_ts.passed)
        self.assertIn("receipt_timestamp_out_of_order", v_ts.diagnostic_codes)

    def test_pixel_unchanged_fake_log_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        # Logs claim EN committed, but textbox ROI pixels never changed.
        fake_en = replace(base.en_commit, after_frame=base.en_commit.before_frame)
        verdict = g11.evaluate_probe(replace(base, en_commit=fake_en))

        self.assertFalse(verdict.passed)
        self.assertIn("pixel_roi_unchanged", verdict.diagnostic_codes)
        self.assertFalse(verdict.checks["en_commit"]["visual_ok"])
        self.assertTrue(verdict.checks["en_commit"]["game_receipt_ok"])

        # Logs claim CJK committed, but textbox ROI pixels never changed from EN frame.
        fake_cjk = replace(base.cjk_commit, after_frame=base.cjk_commit.before_frame)
        verdict_cjk = g11.evaluate_probe(replace(base, cjk_commit=fake_cjk))
        self.assertFalse(verdict_cjk.passed)
        self.assertIn("pixel_roi_unchanged", verdict_cjk.diagnostic_codes)
        self.assertFalse(verdict_cjk.checks["cjk_commit"]["visual_ok"])
        self.assertTrue(verdict_cjk.checks["cjk_commit"]["game_receipt_ok"])

    def test_uniform_tint_change_without_glyph_ink_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        roi = base.context.textbox_roi
        blank_a = g11.render_textbox_frame(roi=roi, text="", box_bg_rgb=(32, 38, 52), caret=False)
        blank_b = g11.render_textbox_frame(roi=roi, text="", box_bg_rgb=(58, 66, 84), caret=False)
        fake_en = replace(base.en_commit, before_frame=blank_a, after_frame=blank_b)
        verdict = g11.evaluate_probe(replace(base, en_commit=fake_en))

        self.assertFalse(verdict.passed)
        self.assertIn("pixel_roi_blank_after_commit", verdict.diagnostic_codes)

    def test_reused_en_screenshot_for_cjk_commit_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        # CJK claims a new commit from empty->EN frame, reusing EN's after_frame.
        reused_cjk = replace(
            base.cjk_commit,
            before_frame=base.en_commit.before_frame,
            after_frame=base.en_commit.after_frame,
        )
        verdict = g11.evaluate_probe(replace(base, cjk_commit=reused_cjk))

        self.assertFalse(verdict.passed)
        self.assertIn("pixel_cjk_identical_to_en_frame", verdict.diagnostic_codes)


class CjkIntegrityAndMojibakeTests(unittest.TestCase):
    """Negative tests for CJK mojibake, replacement chars, CJK drop, and stuck IME pre-edit."""

    def _with_cjk_game_text(self, observed_text: str):
        base = g11.build_synthetic_naming_box_bundle()
        bad_game = replace(base.cjk_commit.game_events[0], text=observed_text)
        bad_cjk = replace(base.cjk_commit, game_events=(bad_game,))
        return g11.evaluate_probe(replace(base, cjk_commit=bad_cjk))

    def test_cjk_replacement_char_and_tofu_rejected(self):
        for corrupted in ("\ufffd\ufffd\ufffd\ufffd", "????", "□□□□"):
            with self.subTest(corrupted=corrupted):
                verdict = self._with_cjk_game_text(corrupted)
                self.assertFalse(verdict.passed)
                self.assertIn("cjk_mojibake_detected", verdict.diagnostic_codes)

    def test_cjk_utf8_as_latin1_cp1252_gbk_mojibake_rejected(self):
        expected = "勇者测试"
        samples = [
            expected.encode("utf-8").decode("latin-1"),
            expected.encode("utf-8").decode("cp1252", errors="replace"),
            expected.encode("utf-8").decode("gbk", errors="replace"),
        ]
        for corrupted in samples:
            with self.subTest(corrupted=repr(corrupted)):
                verdict = self._with_cjk_game_text(corrupted)
                self.assertFalse(verdict.passed)
                self.assertIn("cjk_mojibake_detected", verdict.diagnostic_codes)

    def test_cjk_characters_dropped_or_raw_pinyin_rejected(self):
        for dropped in ("", "勇者", "yongzheceshi"):
            with self.subTest(dropped=dropped):
                verdict = self._with_cjk_game_text(dropped)
                self.assertFalse(verdict.passed)
                self.assertIn("cjk_characters_dropped", verdict.diagnostic_codes)

    def test_ime_preedit_stuck_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        ov_open, ov_commit = base.cjk_commit.overlay_events
        stuck = replace(ov_commit, preedit="yongzhe")
        bad_cjk = replace(base.cjk_commit, overlay_events=(ov_open, stuck))
        verdict = g11.evaluate_probe(replace(base, cjk_commit=bad_cjk))

        self.assertFalse(verdict.passed)
        self.assertIn("ime_preedit_stuck", verdict.diagnostic_codes)


class BCancelPreservationTests(unittest.TestCase):
    """Negative tests for B-cancel wiping, mutating, or stale-committing original text."""

    def test_b_cancel_clearing_original_text_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        roi = base.context.textbox_roi
        wiped_frame = g11.render_textbox_frame(roi=roi, text="", caret=True)
        wiped_readback = replace(base.b_cancel.game_events[0], text="")
        bad_cancel = replace(
            base.b_cancel,
            after_frame=wiped_frame,
            game_events=(wiped_readback,),
        )
        verdict = g11.evaluate_probe(replace(base, b_cancel=bad_cancel))

        self.assertFalse(verdict.passed)
        self.assertIn("b_cancel_original_text_wiped", verdict.diagnostic_codes)
        self.assertIn("pixel_cancel_not_preserved", verdict.diagnostic_codes)

    def test_b_cancel_mutating_original_text_with_draft_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        roi = base.context.textbox_roi
        mutated_frame = g11.render_textbox_frame(roi=roi, text="MutatedDraft99", caret=True)
        mutated_readback = replace(base.b_cancel.game_events[0], text="MutatedDraft99")
        bad_cancel = replace(
            base.b_cancel,
            after_frame=mutated_frame,
            game_events=(mutated_readback,),
        )
        verdict = g11.evaluate_probe(replace(base, b_cancel=bad_cancel))

        self.assertFalse(verdict.passed)
        self.assertIn("b_cancel_original_text_mutated", verdict.diagnostic_codes)
        self.assertIn("pixel_cancel_not_preserved", verdict.diagnostic_codes)

    def test_b_cancel_split_dual_evidence_failures_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        roi = base.context.textbox_roi

        # Case A: Screenshot untouched, but game buffer silently wiped.
        wiped_log_only = replace(
            base.b_cancel,
            game_events=(replace(base.b_cancel.game_events[0], text=""),),
        )
        v_a = g11.evaluate_probe(replace(base, b_cancel=wiped_log_only))
        self.assertFalse(v_a.passed)
        self.assertTrue(v_a.checks["b_cancel"]["visual_ok"])
        self.assertFalse(v_a.checks["b_cancel"]["game_readback_ok"])
        self.assertIn("b_cancel_original_text_wiped", v_a.diagnostic_codes)

        # Case B: Game readback claims preserved, but screen pixels actually mutated.
        mutated_pixels_only = replace(
            base.b_cancel,
            after_frame=g11.render_textbox_frame(roi=roi, text="MutatedDraft99", caret=True),
        )
        v_b = g11.evaluate_probe(replace(base, b_cancel=mutated_pixels_only))
        self.assertFalse(v_b.passed)
        self.assertFalse(v_b.checks["b_cancel"]["visual_ok"])
        self.assertTrue(v_b.checks["b_cancel"]["game_readback_ok"])
        self.assertIn("pixel_cancel_not_preserved", v_b.diagnostic_codes)

    def test_b_cancel_stale_commit_event_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()
        stale_game = replace(base.b_cancel.game_events[0], submitted=True)
        bad_cancel = replace(base.b_cancel, game_events=(stale_game,))
        verdict = g11.evaluate_probe(replace(base, b_cancel=bad_cancel))

        self.assertFalse(verdict.passed)
        self.assertIn("b_cancel_stale_commit_detected", verdict.diagnostic_codes)

    def test_b_cancel_vacuous_or_wrong_trigger_or_missing_readback_rejected(self):
        base = g11.build_synthetic_naming_box_bundle()

        vacuous = replace(base.b_cancel, draft_text=base.b_cancel.original_text)
        v_vac = g11.evaluate_probe(replace(base, b_cancel=vacuous))
        self.assertFalse(v_vac.passed)
        self.assertIn("b_cancel_vacuous_edit", v_vac.diagnostic_codes)

        wrong_trigger = replace(base.b_cancel, cancel_trigger="Enter")
        v_trig = g11.evaluate_probe(replace(base, b_cancel=wrong_trigger))
        self.assertFalse(v_trig.passed)
        self.assertIn("b_cancel_wrong_trigger", v_trig.diagnostic_codes)

        not_closed = replace(base.b_cancel, osk_closed_after_cancel=False)
        v_open = g11.evaluate_probe(replace(base, b_cancel=not_closed))
        self.assertFalse(v_open.passed)
        self.assertIn("b_cancel_osk_not_closed", v_open.diagnostic_codes)

        no_readback = replace(base.b_cancel, game_events=())
        v_rb = g11.evaluate_probe(replace(base, b_cancel=no_readback))
        self.assertFalse(v_rb.passed)
        self.assertIn("b_cancel_missing_game_readback", v_rb.diagnostic_codes)

    def test_missing_mandatory_phases_and_malformed_payload_fail_closed(self):
        base = g11.build_synthetic_naming_box_bundle()
        no_cjk = g11.evaluate_probe(replace(base, cjk_commit=None))
        self.assertFalse(no_cjk.passed)
        self.assertIn("missing_cjk_commit_evidence", no_cjk.diagnostic_codes)

        malformed = g11.evaluate_probe({"context": "not-a-dict"})
        self.assertFalse(malformed.passed)
        self.assertIn("invalid_probe_payload", malformed.diagnostic_codes)


class CliJsonContractTests(unittest.TestCase):
    """CLI entrypoint JSON output & exit-code contract verification."""

    def test_cli_self_check_json_contract(self):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            rc = g11.main(["--self-check", "--json"])
        self.assertEqual(rc, 0)
        payload = json.loads(stdout.getvalue())
        self.assertEqual(payload["schema"], g11.SCHEMA_NAME)
        self.assertEqual(payload["schema_version"], g11.SCHEMA_VERSION)
        self.assertEqual(payload["source"], g11.SOURCE)
        self.assertEqual(payload["mode"], "self-check")
        self.assertEqual(payload["device_qa"], "not_run")
        self.assertTrue(payload["passed"])
        self.assertEqual(payload["verdict"], "pass")
        self.assertEqual(
            set(payload["cases"].keys()),
            {
                "naming_box_g1101",
                "chat_box_g1102",
                "save_slot_g1101",
                "stone_story_title_screen",
                "empty_placeholder_box",
                "overlay_only_no_game_receipt",
            },
        )
        for case_name, info in payload["cases"].items():
            self.assertTrue(info["ok"], f"self-check case failed: {case_name}: {info}")

    def test_cli_evaluate_positive_and_negative_json_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            pos_path = Path(tmp) / "naming_pass.json"
            pos_path.write_text(
                json.dumps(g11.build_synthetic_naming_box_bundle().to_dict()),
                encoding="utf-8",
            )
            out_pass = io.StringIO()
            with contextlib.redirect_stdout(out_pass):
                rc_pass = g11.main(["--evaluate", str(pos_path), "--json"])
            self.assertEqual(rc_pass, 0)
            pass_data = json.loads(out_pass.getvalue())
            self.assertTrue(pass_data["passed"])
            self.assertEqual(pass_data["verdict"], "pass")
            self.assertEqual(pass_data["row"], "G11.01")
            self.assertEqual(pass_data["device_qa"], "not_run")

            neg_path = Path(tmp) / "stone_story_fail.json"
            neg_path.write_text(
                json.dumps(g11.build_stone_story_title_screen_bundle().to_dict()),
                encoding="utf-8",
            )
            out_fail = io.StringIO()
            with contextlib.redirect_stdout(out_fail):
                rc_fail = g11.main(["--evaluate", str(neg_path), "--json"])
            self.assertEqual(rc_fail, 2)
            fail_data = json.loads(out_fail.getvalue())
            self.assertFalse(fail_data["passed"])
            self.assertEqual(fail_data["verdict"], "fail")
            self.assertIn("stone_story_title_screen_false_positive_blocked", fail_data["diagnostic_codes"])
            self.assertIn("no_ingame_textbox", fail_data["diagnostic_codes"])

    def test_cli_plan_and_missing_file_fail_closed(self):
        out_plan = io.StringIO()
        with contextlib.redirect_stdout(out_plan):
            rc_plan = g11.main(["--plan", "--json"])
        self.assertEqual(rc_plan, 0)
        plan_data = json.loads(out_plan.getvalue())
        self.assertEqual(plan_data["device_qa"], "not_run")
        self.assertIn("G11.01", plan_data["rows"])
        self.assertIn("G11.02", plan_data["rows"])

        out_missing = io.StringIO()
        with contextlib.redirect_stdout(out_missing):
            rc_missing = g11.main(["--evaluate", "nonexistent_g11_bundle_file.json", "--json"])
        self.assertEqual(rc_missing, 2)
        miss_data = json.loads(out_missing.getvalue())
        self.assertFalse(miss_data["passed"])
        self.assertEqual(miss_data["diagnostic_codes"], ["invalid_probe_payload"])


if __name__ == "__main__":
    unittest.main()
