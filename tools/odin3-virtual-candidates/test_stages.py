"""Synthetic input only. Run locally with python -B test_stages.py."""

import json
import unittest
from unittest.mock import patch

import stages
from stages import summarize_stage


class Diagnostics(unittest.TestCase):
    def test_empty_and_unknown_text_have_no_findings(self):
        empty = {
            "lines": 0,
            "errors": {},
            "signals": {},
            "legacy_bad_surface_hits": 0,
            "truncated": False,
        }
        self.assertEqual(summarize_stage(""), empty)
        self.assertEqual(summarize_stage("unknown\n"), dict(empty, lines=1))
        with self.assertRaises(TypeError):
            summarize_stage(b"private data")

    def test_legacy_occurrences_and_diagnostic_lines_are_distinct(self):
        log = (
            "\x1b[31mERROR\x1b[0m EGL_BAD_SURFACE / BAD_SURFACE\r\n"
            "bad_surface\n"
            "libEGL warning: eglSwapBuffers failed (0x300d)\r"
            "0x300d unrelated\n"
            "X_BAD_SURFACE_SUFFIX\n"
        )
        result = summarize_stage(log)
        self.assertEqual(result["lines"], 5)
        self.assertEqual(result["legacy_bad_surface_hits"], 3)
        self.assertEqual(result["errors"], {"egl_bad_surface": 3, "egl_swap": 1})
        self.assertEqual(result["signals"], {"error_level": 1, "warning_level": 1})

    def test_known_egl_failures_do_not_become_a_single_surface_category(self):
        result = summarize_stage(
            "eglInitialize failed: EGL_NOT_INITIALIZED\n"
            "EGL_BAD_NATIVE_WINDOW EGL_CONTEXT_LOST EGL_BAD_ALLOC\n"
            "eglMakeCurrent failed: EGL_BAD_MATCH EGL_BAD_MATCH\n"
            '{"ok":false,"error":"egl_swap"}\n'
        )
        self.assertEqual(result["errors"], dict.fromkeys((
            "egl_init", "egl_not_initialized", "egl_bad_native_window",
            "egl_context_lost", "egl_bad_alloc", "egl_surface", "egl_bad_match",
            "egl_swap",
        ), 1))

    def test_known_compositor_messages_and_render_hints(self):
        result = summarize_stage(
            "[INFO] winit: EGL version: 1.5\n"
            "GPU: Adreno 830\n"
            "llvmpipe, lavapipe\n"
            "failed to open seat: Permission denied\n"
            "failed to open device: EACCES\n"
            "failed to import DMA-BUF\n"
            "atomic commit failed\n"
            "VK_ERROR_DEVICE_LOST\n"
            "thread 'main' panicked at some location"
        )
        self.assertEqual(result["signals"], {
            "winit": 1, "egl_version": 1, "adreno": 1, "software_renderer": 1,
        })
        self.assertEqual(result["errors"], {
            "seat_open": 1, "device_open": 1, "permission_denied": 2,
            "drm_atomic": 1, "gpu_fault": 1, "dmabuf_import": 1, "fatal": 1,
        })

    def test_no_untrusted_text_or_protocol_payload_in_summary(self):
        marker = "not-for-export"
        log = (
            f'xdg_toplevel@9.set_title("{marker} llvmpipe EGL_BAD_ALLOC")\n'
            f'zwp_text_input_v3#8.commit_string("{marker} Adreno permission denied")\n'
            f'wl_display@1.error(wl_surface@8, 2, "{marker} GPU reset")\n'
            f"unknown {marker} error_path={marker}\n"
            f"failed to connect to a Wayland display {marker}\n"
        )
        result = summarize_stage(log)
        self.assertEqual(result["errors"], {"wayland_protocol": 1, "wayland_connect": 1})
        self.assertEqual(result["signals"], {})
        self.assertNotIn(marker, json.dumps(result))
        self.assertEqual(result, summarize_stage(log.replace(marker, "other")))

    def test_protocol_requests_are_not_qualified_frame_feedback(self):
        result = summarize_stage(
            "Aurora: native Wayland viewport confirmed\n"
            "-> xdg_toplevel#10.set_fullscreen(nil)\n"
            "-> zwp_linux_buffer_params_v1@7.create_immed(new id wl_buffer@9, 1920, 1080, 0, 0)\n"
            "-> zwp_linux_buffer_params_v1@8.create_immed(new id wl_buffer@11, 1280, 720, 0, 0)\n"
            "-> wl_surface@5.frame(new id wl_callback@6)\n"
            "-> wl_surface@5.attach(wl_buffer@9, 0, 0)\n"
            "-> wl_surface@5.commit()\n"
            "-> wl_surface@5.attach(nil, 0, 0)\n"
            "wl_callback@6.done(0)\n"
            "wl_callback#7.done(123)\n"
            "wp_presentation_feedback@4.presented(0, 0, 12)\n"
            "wp_presentation_feedback#12.discarded()\n"
        )
        self.assertEqual(result["errors"], {})
        self.assertEqual(result["signals"], {
            "native_wayland": 1, "fullscreen_request": 1, "dmabuf_1080p_request": 1,
            "frame_request": 1, "buffer_attach": 1, "surface_commit": 1,
            "callback_done": 2, "presentation": 1, "presentation_discarded": 1,
        })

    def test_windows_do_not_share_state(self):
        opening = summarize_stage("EGL_BAD_SURFACE")
        active = summarize_stage("wl_surface@8.commit()")
        teardown = summarize_stage("wayland_read: Broken pipe")
        self.assertEqual(opening["errors"], {"egl_bad_surface": 1})
        self.assertEqual(active["errors"], {})
        self.assertEqual(teardown["errors"], {"wayland_io": 1, "connection_lost": 1})

    def test_ambiguous_words_are_not_egl_error_codes(self):
        result = summarize_stage(
            "plugin NOT_INITIALIZED\n"
            "other CONTEXT_LOST\n"
            "GL_NO_ERROR\n"
            "wl_display@1: error 3: invalid object\n"
        )
        self.assertEqual(result["errors"], {"wayland_protocol": 1})

    def test_limits_are_reported(self):
        for key, limit, text in (
            ("MAX_LINES", 1, "first\nBAD_SURFACE"),
            ("MAX_CHARS", 5, "first BAD_SURFACE"),
            ("MAX_LINE_CHARS", 5, "first BAD_SURFACE"),
        ):
            with self.subTest(key=key), patch.object(stages, key, limit):
                result = summarize_stage(text)
                self.assertTrue(result["truncated"])
                self.assertEqual(result["errors"], {})
                self.assertFalse(summarize_stage("first")["truncated"])


if __name__ == "__main__":
    unittest.main()
