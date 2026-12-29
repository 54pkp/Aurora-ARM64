"""Offline unit tests for TB-0c capture helper, C5-W92 QAM edge-detection fix,
mandatory VVVVVV + 已安装 context gate, 3 mandatory raw hardware screenshots,
and Pillow/OCR graceful degradation.
"""

import contextlib
import io
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest import mock
import zlib

import tb0c_capture_helper as h

W, H = h.NATIVE_WIDTH, h.NATIVE_HEIGHT


def _make_canvas(bg_rgb=(18, 22, 28)):
    buf = bytearray(W * H * 3)
    row = bytes(bg_rgb) * W
    stride = W * 3
    for y in range(H):
        buf[y * stride : (y + 1) * stride] = row
    return buf


def _fill_rect(buf, x0, y0, x1, y1, rgb):
    x0 = max(0, x0)
    y0 = max(0, y0)
    x1 = min(W, x1)
    y1 = min(H, y1)
    if x1 <= x0 or y1 <= y0:
        return
    span = bytes(rgb) * (x1 - x0)
    stride = W * 3
    for y in range(y0, y1):
        off = y * stride + x0 * 3
        buf[off : off + len(span)] = span


def _paint_qam_shell(
    buf,
    *,
    panel_width=492,
    rail_width=68,
    rail_active_height=112,
    paint_divider=True,
    sharp_left_backdrop=False,
):
    """Paint a realistic 1080p QAM shell (blurred backdrop, top/footer bars, icon rail with ~0.810 bg ratio, divider)."""
    if sharp_left_backdrop:
        # Sharp high-contrast horizontal bars in left blur ROI to simulate missing backdrop blur.
        for y in range(445, 835):
            color = (210, 210, 210) if (y % 4 < 2) else (15, 15, 15)
            _fill_rect(buf, 0, y, 1200, y + 1, color)

    # Global topbar & footer bar
    _fill_rect(buf, 0, 0, W, 56, (2, 6, 6))
    _fill_rect(buf, 0, 1024, W, H, (8, 12, 16))

    panel_left = W - panel_width
    divider_x = panel_left + rail_width

    # Continuous #0E141B QAM panel surface (y=56..1024)
    _fill_rect(buf, panel_left, 56, W, 1024, h.QAM_PANEL_BG_RGB)

    # Active rail tab highlight block (#272C32) covering ~19% of y=237..864 (~0.810 #0E141B ratio -> triggers old 0.82 bug!)
    tab_y0 = 360
    tab_y1 = tab_y0 + rail_active_height
    _fill_rect(buf, panel_left, tab_y0, divider_x, tab_y1, h.QAM_RAIL_ACTIVE_FOCUSED_RGB)

    # Paint rail tab icons down the center of the icon rail
    icon_cx = panel_left + rail_width // 2
    for idx in range(7):
        iy = 150 + idx * 92
        color = (255, 255, 255) if tab_y0 <= iy <= tab_y1 else (139, 146, 154)
        _fill_rect(buf, icon_cx - 8, iy, icon_cx + 8, iy + 16, color)

    # 1px vertical rail/content hairline divider (#272C32)
    if paint_divider:
        _fill_rect(buf, divider_x, 56, divider_x + 1, 1024, h.QAM_RAIL_ACTIVE_FOCUSED_RGB)

    return panel_left, divider_x


def _paint_quick_settings_png(
    path,
    *,
    panel_width=492,
    rail_width=68,
    rail_active_height=118,
    bottom_clip_luma=None,
    sharp_left_backdrop=False,
    backdrop_dark_gray_block=False,
):
    buf = _make_canvas(bg_rgb=(16, 28, 42))
    if backdrop_dark_gray_block:
        # Stress-test: solid #23262E region in exposed backdrop left of QAM must NOT false-trigger panel edge.
        _fill_rect(buf, 1180, 56, W - panel_width, 1024, h.QAM_RAIL_ACTIVE_UNFOCUSED_RGB)
    _panel_left, divider_x = _paint_qam_shell(
        buf,
        panel_width=panel_width,
        rail_width=rail_width,
        rail_active_height=rail_active_height,
        sharp_left_backdrop=sharp_left_backdrop,
    )
    cx0 = divider_x + 24
    # Paint Quick Settings title + brightness/audio sliders + toggles cleanly above y=950.
    _fill_rect(buf, cx0, 88, cx0 + 160, 114, (230, 232, 235))
    _fill_rect(buf, cx0, 170, W - 24, 178, (26, 159, 255))
    _fill_rect(buf, cx0, 260, W - 24, 268, (26, 159, 255))
    for row_y in (360, 440, 520, 600):
        _fill_rect(buf, cx0, row_y, cx0 + 180, row_y + 18, (220, 222, 223))
        _fill_rect(buf, W - 82, row_y, W - 28, row_y + 24, (50, 55, 61))
    if bottom_clip_luma is not None:
        v = int(bottom_clip_luma)
        _fill_rect(buf, cx0, 1012, cx0 + 140, 1020, (v, v, v))
    Path(path).write_bytes(h.encode_png_rgb(W, H, buf))


def _paint_decky_root_png(
    path,
    *,
    panel_width=492,
    rail_width=68,
    include_top_bar=True,
    include_first_plugin_row=True,
    include_blue_hero_card=False,
):
    buf = _make_canvas(bg_rgb=(18, 26, 36))
    _panel_left, divider_x = _paint_qam_shell(
        buf, panel_width=panel_width, rail_width=rail_width, rail_active_height=118
    )
    cx0 = divider_x + 16
    cx1 = W - 16
    if include_top_bar:
        # Compact single-row Decky header bar (~56px tall, y=62..118)
        _fill_rect(buf, cx0, 78, cx0 + 110, 100, (235, 238, 242))
        _fill_rect(buf, cx1 - 68, 76, cx1 - 44, 100, (195, 200, 208))
        _fill_rect(buf, cx1 - 30, 76, cx1 - 6, 100, (195, 200, 208))
        _fill_rect(buf, divider_x + 1, 118, W, 119, (39, 44, 50))
    if include_blue_hero_card:
        # Legacy blue hero card (y=124..286, saturated indigo/blue fill)
        _fill_rect(buf, cx0, 124, cx1, 286, (28, 78, 152))
        _fill_rect(buf, cx0 + 18, 150, cx0 + 210, 174, (240, 245, 255))
    if include_first_plugin_row:
        row_y0 = 304 if include_blue_hero_card else 134
        # First plugin list row card (#23262E) + crisp white plugin title ink
        _fill_rect(buf, cx0, row_y0, cx1, row_y0 + 62, (35, 38, 46))
        _fill_rect(buf, cx0 + 16, row_y0 + 20, cx0 + 40, row_y0 + 44, (210, 214, 220))
        _fill_rect(buf, cx0 + 54, row_y0 + 22, cx0 + 220, row_y0 + 38, (230, 232, 235))
        # Second plugin row
        _fill_rect(buf, cx0, row_y0 + 74, cx1, row_y0 + 136, (35, 38, 46))
        _fill_rect(buf, cx0 + 54, row_y0 + 96, cx0 + 200, row_y0 + 112, (220, 222, 225))
    Path(path).write_bytes(h.encode_png_rgb(W, H, buf))


def _paint_decky_plugin_png(
    path,
    *,
    panel_width=492,
    rail_width=68,
    include_back_bar=True,
    white_border_1px=False,
    inset_white_border_px=0,
    white_side_margins_px=0,
):
    buf = _make_canvas(bg_rgb=(18, 26, 36))
    _panel_left, divider_x = _paint_qam_shell(
        buf, panel_width=panel_width, rail_width=rail_width, rail_active_height=118
    )
    content_x0 = divider_x + 1
    if include_back_bar:
        # Compact back bar: `< Vela` on left half of y=62..118
        _fill_rect(buf, content_x0 + 16, 78, content_x0 + 30, 100, (240, 242, 245))
        _fill_rect(buf, content_x0 + 42, 80, content_x0 + 148, 98, (235, 238, 242))
        _fill_rect(buf, content_x0, 118, W, 119, (39, 44, 50))

    # Full-bleed dark 420px WebView canvas (no white border, normal internal plugin UI + centered focused button)
    _fill_rect(buf, content_x0, 122, W, 1024, (20, 25, 33))
    # Internal plugin heading & focused white button safely inside margins (must NOT false-positive!)
    _fill_rect(buf, content_x0 + 24, 180, content_x0 + 210, 198, (228, 230, 233))
    _fill_rect(buf, content_x0 + 24, 300, W - 24, 348, (245, 245, 245))
    _fill_rect(buf, content_x0 + 60, 316, content_x0 + 200, 332, (25, 28, 34))

    if white_border_1px:
        # 1px solid white border flush around the WebView
        _fill_rect(buf, content_x0 + 1, 124, W, 125, (255, 255, 255))
        _fill_rect(buf, content_x0 + 1, 1021, W, 1022, (255, 255, 255))
        _fill_rect(buf, content_x0 + 1, 124, content_x0 + 2, 1022, (255, 255, 255))
        _fill_rect(buf, W - 1, 124, W, 1022, (255, 255, 255))

    if inset_white_border_px > 0:
        # Inset 2px white hard border box (exact Wave 90 real Odin 3 Vela screenshot defect!)
        ins = inset_white_border_px
        _fill_rect(buf, content_x0 + ins, 280, W - ins, 282, (245, 245, 245))
        _fill_rect(buf, content_x0 + ins, 962, W - ins, 964, (245, 245, 245))
        _fill_rect(buf, content_x0 + ins, 280, content_x0 + ins + 2, 964, (245, 245, 245))
        _fill_rect(buf, W - ins - 2, 280, W - ins, 964, (245, 245, 245))

    if white_side_margins_px > 0:
        m = white_side_margins_px
        _fill_rect(buf, content_x0, 124, content_x0 + m, 1022, (250, 250, 250))
        _fill_rect(buf, W - m, 124, W, 1022, (250, 250, 250))

    Path(path).write_bytes(h.encode_png_rgb(W, H, buf))


class QamEdgeDetectionC5W92RegressionTests(unittest.TestCase):
    def test_detects_0810_icon_rail_on_492px_calibrated_panel_that_old_082_skipped(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "qam-492-rail0810.png"
            # rail_active_height=118 lowers #0E141B column ratio in the icon rail to ~0.810 (< legacy 0.82!).
            _paint_quick_settings_png(p, panel_width=492, rail_width=68, rail_active_height=118)
            w, ht, rgb, _dec = h.decode_png_rgb(p)
            geom = h.detect_qam_panel_bounds(w, ht, rgb)

            self.assertTrue(geom["ok"])
            self.assertEqual(geom["panel_left_x"], 1428)
            self.assertEqual(geom["panel_width_px"], 492)
            self.assertEqual(geom["divider_x"], 1496)
            self.assertEqual(geom["rail_width_px"], 68)
            self.assertEqual(geom["content_width_px"], 424)
            # Explicitly confirm this rail sits below legacy 0.82 threshold (exact C5-W92 bug!).
            self.assertLess(geom["rail_bg_ratio_median"], h.LEGACY_BUGGY_PANEL_RATIO_THRESHOLD)
            self.assertTrue(geom["legacy_082_would_have_skipped_rail"])

    def test_detects_real_660px_bloat_instead_of_misreporting_566px(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "qam-660-wave90-bloat.png"
            _paint_quick_settings_png(p, panel_width=660, rail_width=90, rail_active_height=118)
            res = h.verify_qam_quick_settings(p, ocr_text="亮度\n音频\n其他\nWi-Fi", use_ocr=False)

            geom = res["geometry"]
            self.assertTrue(geom["ok"])
            # Must lock onto outer rail edge x=1260 (660px), NEVER skip rail to x=1354 (566px)!
            self.assertEqual(geom["panel_left_x"], 1260)
            self.assertEqual(geom["panel_width_px"], 660)
            self.assertEqual(geom["divider_x"], 1350)
            self.assertEqual(geom["rail_width_px"], 90)
            self.assertEqual(geom["content_width_px"], 570)
            self.assertTrue(geom["legacy_082_would_have_skipped_rail"])
            self.assertFalse(res["pass"])
            self.assertFalse(res["checks"]["width_near_492"])
            self.assertFalse(res["checks"]["no_174_bloat"])

    def test_ignores_dark_gray_backdrop_and_catches_gray_bottom_row_clipping(self):
        with tempfile.TemporaryDirectory() as td:
            # Backdrop with #23262E patch must not fool panel edge detector.
            p_ok = Path(td) / "qam-dark-backdrop.png"
            _paint_quick_settings_png(p_ok, backdrop_dark_gray_block=True)
            res_ok = h.verify_qam_quick_settings(p_ok, ocr_text="亮度\n音频", use_ocr=False)
            self.assertTrue(res_ok["pass"], res_ok)
            self.assertEqual(res_ok["geometry"]["panel_left_x"], 1428)

            # Gray clipped bottom text (luma=80 < old 120 threshold, >= fixed 65 threshold) MUST fail!
            p_clip = Path(td) / "qam-gray-clip.png"
            _paint_quick_settings_png(p_clip, bottom_clip_luma=80)
            res_clip = h.verify_qam_quick_settings(p_clip, ocr_text="亮度\n音频", use_ocr=False)
            self.assertFalse(res_clip["pass"])
            self.assertFalse(res_clip["checks"]["no_bottom_clip"])
            self.assertGreater(res_clip["bottom_clip_ink_px"], h.BOTTOM_CLIP_MAX_PIXELS)


class WattageRegexCompatibilityTests(unittest.TestCase):
    def test_keeps_legacy_global_caseless_wattage_matching(self):
        for text in ("8w", "12.5 W", "450mW", "4MW", "12 watts", "1 WATT", "8.2\u74e6"):
            with self.subTest(text=text):
                self.assertIsNotNone(h.WATTAGE_TELEMETRY_RE.search(text))
        for text in ("x8w", "1.5wattage", "7mw_extra", "90 Hz"):
            with self.subTest(text=text):
                self.assertIsNone(h.WATTAGE_TELEMETRY_RE.search(text))


class MandatoryContextGateTests(unittest.TestCase):
    def test_accepts_vvvvvv_and_installed_tab_variants(self):
        for ctx in (
            {"home_game": "VVVVVV", "home_appid": 70300, "library_tab": "已安装"},
            {"game_name": "\x1b[32mVVVVVV\x1b[0m", "appid": "70300", "library_tab": "已安装 119"},
            {"home_state": {"focused_label": "VVVVVV", "appid": 70300}, "library_state": {"subtab": "已安装（119）"}},
            {"home_game": "vvvvvv", "library_tab": "已安装(42)"},
        ):
            with self.subTest(ctx=ctx):
                res = h.validate_tb0c_capture_context(ctx)
                self.assertTrue(res["pass"], res)
                self.assertEqual(res["errors"], [])

    def test_rejects_wrong_game_wrong_appid_and_wrong_library_tab(self):
        cases = (
            ({"home_game": "空之轨迹 the 1st", "library_tab": "已安装"}, "context.wrong_game_not_vvvvvv"),
            ({"home_game": "Stone Story RPG", "library_tab": "已安装"}, "context.wrong_game_not_vvvvvv"),
            ({"home_game": "VVVVVV", "home_appid": 553420, "library_tab": "已安装"}, "context.wrong_appid_not_70300"),
            ({"home_game": "VVVVVV", "library_tab": "所有游戏 12399"}, "context.wrong_library_tab_not_installed"),
            ({"home_game": "VVVVVV", "library_tab": "All Games"}, "context.wrong_library_tab_not_installed"),
            ({"home_game": "VVVVVV", "library_tab": "Installed"}, "context.wrong_library_tab_not_installed"),
            ({"library_tab": "已安装"}, "context.missing_game_identity"),
            ({"home_game": "VVVVVV"}, "context.missing_library_tab"),
        )
        for ctx, expected_err in cases:
            with self.subTest(expected_err=expected_err, ctx=ctx):
                res = h.validate_tb0c_capture_context(ctx)
                self.assertFalse(res["pass"])
                self.assertIn(expected_err, res["errors"])

        # require_appid=True demands explicit AppID 70300.
        res_no_id = h.validate_tb0c_capture_context({"home_game": "VVVVVV", "library_tab": "已安装"}, require_appid=True)
        self.assertFalse(res_no_id["pass"])
        self.assertIn("context.missing_vvvvvv_appid", res_no_id["errors"])


class MandatoryHardwareScreenshotsTests(unittest.TestCase):
    def test_qam_quick_settings_enforces_492px_no_hci0_and_no_wattage(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "qam-quick-settings.png"
            _paint_quick_settings_png(p)

            clean_text = "快速设置\n亮度\n音频\n其他\n飞行模式\nWi-Fi\n蓝牙\n夜间模式\n内置屏幕 显示缩放\n自动缩放 UI\n100% 120Hz Wave90"
            ok_res = h.verify_qam_quick_settings(p, ocr_text=clean_text, use_ocr=False)
            self.assertTrue(ok_res["pass"], ok_res)
            self.assertTrue(ok_res["checks"]["no_hci0_bluetooth"])
            self.assertTrue(ok_res["checks"]["no_wattage_telemetry"])

            # Forbidden Bluetooth adapter string `hci0` MUST fail.
            for bad_bt in ("蓝牙快速连接 hci0", "Bluetooth adapter HCI0 ready", "hci1 connected"):
                with self.subTest(bad_bt=bad_bt):
                    r = h.verify_qam_quick_settings(p, ocr_text=bad_bt, use_ocr=False)
                    self.assertFalse(r["pass"])
                    self.assertFalse(r["checks"]["no_hci0_bluetooth"])

            # Forbidden wattage telemetry readout MUST fail.
            for bad_watt in ("电池 3.1W·38℃", "12.5 W", "450mW", "功率 8.2瓦", "6.4 watts"):
                with self.subTest(bad_watt=bad_watt):
                    r = h.verify_qam_quick_settings(p, ocr_text=bad_watt, use_ocr=False)
                    self.assertFalse(r["pass"])
                    self.assertFalse(r["checks"]["no_wattage_telemetry"])

            # Unblurred left backdrop MUST fail.
            p_sharp = Path(td) / "qam-sharp.png"
            _paint_quick_settings_png(p_sharp, sharp_left_backdrop=True)
            r_sharp = h.verify_qam_quick_settings(p_sharp, ocr_text=clean_text, use_ocr=False)
            self.assertFalse(r_sharp["pass"])
            self.assertFalse(r_sharp["checks"]["blur_ok"])

    def test_qam_decky_root_enforces_compact_bar_plugin_list_and_no_blue_hero(self):
        with tempfile.TemporaryDirectory() as td:
            p_ok = Path(td) / "qam-decky-root.png"
            _paint_decky_root_png(p_ok)
            res_ok = h.verify_qam_decky_root(p_ok, ocr_text="Decky Loader\nArmada Control\nVela", use_ocr=False)
            self.assertTrue(res_ok["pass"], res_ok)
            self.assertTrue(res_ok["checks"]["compact_top_bar_ok"])
            self.assertTrue(res_ok["checks"]["first_row_plugin_list_ok"])
            self.assertTrue(res_ok["checks"]["no_legacy_blue_hero_card"])

            # Legacy blue hero card MUST fail (both blue card pixel check and pushed-down plugin row).
            p_blue = Path(td) / "qam-decky-root-blue.png"
            _paint_decky_root_png(p_blue, include_blue_hero_card=True)
            res_blue = h.verify_qam_decky_root(p_blue, ocr_text="Decky", use_ocr=False)
            self.assertFalse(res_blue["pass"])
            self.assertFalse(res_blue["checks"]["no_legacy_blue_hero_card"])
            self.assertFalse(res_blue["checks"]["first_row_plugin_list_ok"])

            # Stale NPU read-only hero text MUST also fail.
            res_npu_txt = h.verify_qam_decky_root(p_ok, ocr_text="只读 NPU 状态卡", use_ocr=False)
            self.assertFalse(res_npu_txt["pass"])
            self.assertFalse(res_npu_txt["checks"]["no_legacy_blue_hero_card"])

            # Missing compact top bar or missing first-row plugin list MUST fail.
            p_no_top = Path(td) / "qam-decky-root-notop.png"
            _paint_decky_root_png(p_no_top, include_top_bar=False)
            self.assertFalse(h.verify_qam_decky_root(p_no_top, use_ocr=False)["checks"]["compact_top_bar_ok"])

            p_no_list = Path(td) / "qam-decky-root-nolist.png"
            _paint_decky_root_png(p_no_list, include_first_plugin_row=False)
            self.assertFalse(h.verify_qam_decky_root(p_no_list, use_ocr=False)["checks"]["first_row_plugin_list_ok"])

    def test_qam_decky_plugin_enforces_compact_back_bar_and_no_white_webview_border_or_margins(self):
        with tempfile.TemporaryDirectory() as td:
            p_ok = Path(td) / "qam-decky-plugin.png"
            _paint_decky_plugin_png(p_ok)
            res_ok = h.verify_qam_decky_plugin(p_ok, ocr_text="< Vela\nSystem", use_ocr=False)
            self.assertTrue(res_ok["pass"], res_ok)
            self.assertTrue(res_ok["checks"]["webview_width_near_420"])
            self.assertTrue(res_ok["checks"]["compact_back_bar_ok"])
            self.assertTrue(res_ok["checks"]["no_webview_white_border_or_margins"])

            # 1px hard white border around the 420px WebView MUST fail on all 4 edges!
            p_border = Path(td) / "qam-decky-plugin-border.png"
            _paint_decky_plugin_png(p_border, white_border_1px=True)
            res_border = h.verify_qam_decky_plugin(p_border, use_ocr=False)
            self.assertFalse(res_border["pass"])
            self.assertFalse(res_border["checks"]["no_webview_white_border_or_margins"])
            audit = res_border["webview_border_audit"]
            self.assertTrue(audit["has_white_left"])
            self.assertTrue(audit["has_white_right"])
            self.assertTrue(audit["has_white_top"])
            self.assertTrue(audit["has_white_bottom"])

            # Inset 2px white hard border box (real Wave 90 Odin 3 Vela layout defect!) MUST also fail on all 4 edges!
            p_inset = Path(td) / "qam-decky-plugin-inset-border.png"
            _paint_decky_plugin_png(p_inset, inset_white_border_px=24)
            res_inset = h.verify_qam_decky_plugin(p_inset, use_ocr=False)
            self.assertFalse(res_inset["pass"])
            self.assertFalse(res_inset["checks"]["no_webview_white_border_or_margins"])
            inset_audit = res_inset["webview_border_audit"]
            self.assertTrue(inset_audit["has_white_left"])
            self.assertTrue(inset_audit["has_white_right"])
            self.assertTrue(inset_audit["has_white_top"])
            self.assertTrue(inset_audit["has_white_bottom"])

            # White left/right margins around the 420px WebView MUST fail!
            p_margin = Path(td) / "qam-decky-plugin-margin.png"
            _paint_decky_plugin_png(p_margin, white_side_margins_px=4)
            res_margin = h.verify_qam_decky_plugin(p_margin, use_ocr=False)
            self.assertFalse(res_margin["pass"])
            self.assertFalse(res_margin["checks"]["no_webview_white_border_or_margins"])
            self.assertTrue(res_margin["webview_border_audit"]["has_white_left"])
            self.assertTrue(res_margin["webview_border_audit"]["has_white_right"])

            # Missing compact back bar MUST fail!
            p_noback = Path(td) / "qam-decky-plugin-noback.png"
            _paint_decky_plugin_png(p_noback, include_back_bar=False)
            res_noback = h.verify_qam_decky_plugin(p_noback, use_ocr=False)
            self.assertFalse(res_noback["pass"])
            self.assertFalse(res_noback["checks"]["compact_back_bar_ok"])


class GracefulDegradationAndStdlibFallbackTests(unittest.TestCase):
    def _encode_filtered_rgba_png(self, width, height, rgba_rows, filter_type):
        def chunk(ctype, payload):
            crc = zlib.crc32(ctype + payload) & 0xFFFFFFFF
            return struct.pack(">I", len(payload)) + ctype + payload + struct.pack(">I", crc)

        bpp = 4
        stride = width * bpp
        raw = bytearray()
        prev = bytearray(stride)
        for row in rgba_rows:
            raw.append(filter_type)
            enc = bytearray(stride)
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                if filter_type == 0:
                    pred = 0
                elif filter_type == 1:
                    pred = a
                elif filter_type == 2:
                    pred = b
                elif filter_type == 3:
                    pred = (a + b) >> 1
                else:
                    p = a + b - c
                    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                    pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                enc[i] = (row[i] - pred) & 0xFF
            raw.extend(enc)
            prev = bytearray(row)
        ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
        return (
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(bytes(raw), 5))
            + chunk(b"IEND", b"")
        )

    def test_degrades_gracefully_without_pillow_or_ocr_and_decodes_all_png_filters(self):
        with tempfile.TemporaryDirectory() as td:
            p_qam = Path(td) / "qam-quick-settings.png"
            _paint_quick_settings_png(p_qam)

            # Simulate environment without PIL / pytesseract / tesseract CLI.
            with mock.patch.dict(sys.modules, {"PIL": None, "PIL.Image": None, "pytesseract": None}), \
                 mock.patch.object(h.shutil, "which", return_value=None):
                caps = h.detect_runtime_capabilities()
                self.assertFalse(caps["pillow_available"])
                self.assertEqual(caps["png_decoder"], "stdlib")
                self.assertFalse(caps["ocr_available"])
                self.assertEqual(caps["ocr_backend"], "none")

                # Full pixel verification works seamlessly via pure-stdlib PNG decoder!
                res = h.verify_qam_quick_settings(p_qam, use_ocr=True, strict_ocr=False)
                self.assertEqual(res["decoder"], "stdlib")
                self.assertTrue(res["pass"], res)
                self.assertIn("ocr_unavailable_pixel_checks_only", res["warnings"])

                # strict_ocr=True fails closed cleanly when no OCR and no explicit text are available.
                strict = h.verify_qam_quick_settings(p_qam, use_ocr=True, strict_ocr=True)
                self.assertFalse(strict["pass"])
                self.assertIn("qam.ocr_unavailable", strict["errors"])

                # Pure-stdlib decoder handles RGBA + all 5 PNG filter modes (0..4) accurately.
                rgba_rows = [
                    bytes([10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255]),
                    bytes([15, 25, 35, 255, 100, 110, 120, 255, 200, 210, 220, 255]),
                ]
                expected_rgb = bytearray([
                    10, 20, 30, 40, 50, 60, 70, 80, 90,
                    15, 25, 35, 100, 110, 120, 200, 210, 220,
                ])
                for ftype in range(5):
                    with self.subTest(filter_type=ftype):
                        fp = Path(td) / f"rgba-f{ftype}.png"
                        fp.write_bytes(self._encode_filtered_rgba_png(3, 2, rgba_rows, ftype))
                        dw, dh, drgb, dec = h.decode_png_rgb(fp)
                        self.assertEqual((dw, dh, dec), (3, 2, "stdlib"))
                        self.assertEqual(drgb, expected_rgb)


class CaptureSessionBundleAndCliTests(unittest.TestCase):
    def test_capture_session_enforces_context_pre_and_mid_capture_and_verifies_bundle(self):
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td) / "shots"
            valid_ctx = {"home_game": "VVVVVV", "home_appid": 70300, "library_tab": "已安装"}

            def fake_capture(scene, dest):
                if scene == "qam_quick_settings":
                    _paint_quick_settings_png(dest)
                elif scene == "qam_decky_root":
                    _paint_decky_root_png(dest)
                elif scene == "qam_decky_plugin":
                    _paint_decky_plugin_png(dest)
                else:
                    raise AssertionError(scene)

            # 1. Wrong pre-capture context MUST refuse to invoke capture_fn at all!
            capture_spy = mock.Mock(side_effect=fake_capture)
            bad_session = h.TB0cCaptureSession(
                out_dir / "blocked",
                {"home_game": "空之轨迹 the 1st", "library_tab": "所有游戏 12399"},
                capture_spy,
                use_ocr=False,
            )
            with self.assertRaisesRegex(h.CaptureHelperError, r"^context\.pre_capture_failed$"):
                bad_session.run()
            capture_spy.assert_not_called()

            # 2. Mid-capture context drift MUST abort before capturing next shot!
            ctx_seq = iter([
                valid_ctx,  # pre-capture check
                valid_ctx,  # before shot 1
                {"home_game": "VVVVVV", "home_appid": 70300, "library_tab": "所有游戏"},  # drift before shot 2!
            ])
            drift_session = h.TB0cCaptureSession(
                out_dir / "drift",
                lambda: next(ctx_seq),
                fake_capture,
                use_ocr=False,
            )
            with self.assertRaisesRegex(h.CaptureHelperError, r"^context\.mid_capture_drift$"):
                drift_session.run()
            self.assertTrue((out_dir / "drift" / "qam-quick-settings.png").is_file())
            self.assertFalse((out_dir / "drift" / "qam-decky-root.png").exists())

            # 3. Clean full session captures all 3 mandatory raw PNGs, verifies, and writes JSON report!
            session = h.TB0cCaptureSession(
                out_dir / "good",
                valid_ctx,
                fake_capture,
                require_appid=True,
                use_ocr=False,
            )
            rep = session.run(
                ocr_texts={
                    "qam-quick-settings.png": "快速设置\n亮度\n音频\n其他\nWi-Fi\n蓝牙\n夜间模式",
                    "qam-decky-root.png": "Decky Loader\nVela\nArmada Control",
                    "qam-decky-plugin.png": "< Vela\n系统",
                }
            )
            self.assertTrue(rep["pass"], rep)
            self.assertEqual(rep["shots_passed"], 3)
            self.assertEqual(rep["shots_total"], 3)
            self.assertTrue(Path(rep["report_path"]).is_file())
            self.assertLessEqual(len(rep["summary_lines"]), 15)
            for spec in h.MANDATORY_HARDWARE_SHOTS:
                self.assertIn("sha256", rep["shots"][spec["filename"]])

            # 4. CLI end-to-end checks: plan, check-context, verify-qam/decky-root/decky-plugin, verify-bundle.
            ctx_file = Path(td) / "context.json"
            ctx_file.write_text(json.dumps(valid_ctx, ensure_ascii=False), encoding="utf-8")
            ocr_file = Path(td) / "ocr.json"
            ocr_file.write_text(
                json.dumps({"qam-quick-settings.png": "亮度\n音频\n其他"}, ensure_ascii=False),
                encoding="utf-8",
            )

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                self.assertEqual(h.main(["plan"]), 0)
            plan_json = json.loads(buf.getvalue())
            self.assertEqual(plan_json["mandatory_context"]["home_game"], "VVVVVV")
            self.assertEqual(plan_json["mandatory_context"]["library_tab"], "已安装")
            self.assertEqual(len(plan_json["mandatory_screenshots"]), 3)

            buf_ctx = io.StringIO()
            with contextlib.redirect_stdout(buf_ctx):
                self.assertEqual(h.main(["check-context", "--context", str(ctx_file), "--require-appid"]), 0)
            self.assertTrue(json.loads(buf_ctx.getvalue())["pass"])

            buf_bad_ctx = io.StringIO()
            with contextlib.redirect_stdout(buf_bad_ctx):
                self.assertEqual(
                    h.main(["check-context", "--game-name", "OMORI", "--library-tab", "所有游戏"]),
                    2,
                )

            buf_bundle = io.StringIO()
            with contextlib.redirect_stdout(buf_bundle):
                rc = h.main([
                    "verify-bundle",
                    "--shots-dir", str(out_dir / "good"),
                    "--context", str(ctx_file),
                    "--ocr-json", str(ocr_file),
                    "--no-ocr",
                    "--require-appid",
                ])
            self.assertEqual(rc, 0)
            self.assertIn("TB0C_MANDATORY_SHOTS=PASS", buf_bundle.getvalue())

            # Failing bundle when qam-quick-settings.png OCR contains hci0 returns rc=2.
            bad_ocr = Path(td) / "bad_ocr.json"
            bad_ocr.write_text(
                json.dumps({"qam-quick-settings.png": "蓝牙快速连接 hci0\n电池 3.1W"}, ensure_ascii=False),
                encoding="utf-8",
            )
            buf_fail = io.StringIO()
            with contextlib.redirect_stdout(buf_fail):
                rc_fail = h.main([
                    "verify-bundle",
                    "--shots-dir", str(out_dir / "good"),
                    "--context", str(ctx_file),
                    "--ocr-json", str(bad_ocr),
                    "--no-ocr",
                ])
            self.assertEqual(rc_fail, 2)
            self.assertIn("TB0C_MANDATORY_SHOTS=FAIL", buf_fail.getvalue())


if __name__ == "__main__":
    unittest.main()
