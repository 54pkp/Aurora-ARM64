"""Offline invariants of the packaged wlroots 0.20.2 unified diff (no DRM needed).

This verifies patch structure and the contract at the call sites. Application
against the pinned upstream tarball and runtime KMS behavior are separate tests.
"""
import re
import unittest
from pathlib import Path

PATCH = (Path(__file__).resolve().parents[1] / "packaging" / "odin3" /
         "experiments" / "wlroots-0.20.2-rotation.patch")
HUNK = re.compile(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(?: .*)?")


def parse_patch(raw):
    """Validate actual hunk lengths and collect only the postimage excerpts."""
    if not raw.endswith(b"\n") or b"\r" in raw:
        raise ValueError("the patch must be LF-terminated throughout")
    lines = raw.decode("utf-8").splitlines()
    images = {}
    i = 0
    while i < len(lines):
        header = lines[i]
        if not header.startswith("--- a/"):
            raise ValueError("missing old file header: " + header)
        path = header[6:]
        if path in images or i + 1 >= len(lines) or lines[i + 1] != "+++ b/" + path:
            raise ValueError("duplicate or mismatched file header: " + path)
        chunks = []
        i += 2
        old_end = new_end = 0
        while i < len(lines) and not lines[i].startswith("--- a/"):
            m = HUNK.fullmatch(lines[i])
            if not m:
                raise ValueError("malformed hunk header: " + lines[i])
            old, new = int(m[1]), int(m[3])
            if old < old_end or new < new_end:
                raise ValueError("overlapping hunks in " + path)
            if old - old_end != new - new_end:
                raise ValueError("unequal unchanged hunk gap in " + path)
            old_count, new_count = int(m[2] or 1), int(m[4] or 1)
            old_end, new_end = old + old_count, new + new_count
            i += 1
            seen_old = seen_new = 0
            image = []
            while i < len(lines) and (seen_old < old_count or seen_new < new_count):
                line = lines[i]
                if not line or line[0] not in " +-":
                    raise ValueError("bad line or truncated hunk in " + path)
                seen_old += line[0] != "+"
                seen_new += line[0] != "-"
                if line[0] != "-":
                    image.append(line[1:])
                i += 1
            if (seen_old, seen_new) != (old_count, new_count):
                raise ValueError("incorrect hunk counts in " + path)
            chunks.append("\n".join(image))
        if not chunks:
            raise ValueError("no hunks in " + path)
        images[path] = "\n/* ... omitted context ... */\n".join(chunks)
    if not images:
        raise ValueError("empty patch")
    return images


def compact_c(code):
    """Collapse whitespace and discard comments so prose cannot satisfy a check."""
    return " ".join(re.sub(r"//[^\n]*|/\*[\s\S]*?\*/", "", code).split())


class WlrootsPatchTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.images = parse_patch(PATCH.read_bytes())
        cls.atomic = compact_c(cls.images["backend/drm/atomic.c"])
        cls.drm = compact_c(cls.images["backend/drm/drm.c"])

    def test_unified_diff_lf_hunks_and_private_files(self):
        self.assertEqual(set(self.images), {
            "backend/drm/atomic.c", "backend/drm/drm.c", "backend/drm/properties.c",
            "include/backend/drm/drm.h", "include/backend/drm/properties.h",
            "include/types/wlr_output.h", "types/output/state.c", "types/scene/wlr_scene.c",
        })
        # Negative controls ensure the parser rejects incorrect body lengths
        # and CRLF rather than simply trusting hunk headers.
        good = b"--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n"
        self.assertEqual(parse_patch(good), {"f": "new"})
        for bad in (good.replace(b"+1 @@", b"+1,2 @@"), good.replace(b"\n", b"\r\n"),
                    good + b"+unexpected\n", good[:-1],
                    good + b"@@ -5 +6 @@\n-a\n+b\n"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                parse_patch(bad)

    def test_complete_bsearch_tables_are_ascii_sorted(self):
        tables = self.images["backend/drm/properties.c"]
        for kind, needed in (("plane", {"COLOR_PIPELINE", "CRTC_ID", "FB_ID", "rotation"}),
                             ("crtc", {"ACTIVE", "CTM", "DEGAMMA_LUT", "GAMMA_LUT", "MODE_ID"})):
            with self.subTest(kind=kind):
                match = re.search(r"\b" + kind + r"_info\[\] = \{(.*?)^#undef INDEX\s*\};",
                                  tables, re.M | re.S)
                self.assertIsNotNone(match, "include the full table in diff context")
                body = match.group(1)
                self.assertNotIn("omitted context", body)
                entries = re.findall(r'\{\s*"([^"]+)",\s*INDEX\((\w+)\)\s*\}', body)
                names = [name for name, field in entries]
                self.assertTrue(needed.issubset(names))
                self.assertEqual(names, sorted(set(names), key=lambda s: s.encode("ascii")))
                for name, field in entries:
                    self.assertEqual(field, name.lower())

    def test_atomic_cap_marker_and_initial_plane_read(self):
        self.assertIn("#ifndef DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE "
                      "#define DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE 7 #endif", self.drm)
        negotiated = self.drm.index("drm->iface = &atomic_iface;")
        enabled = self.drm.index("if (drm->iface == &atomic_iface) { "
                                 "drm->odin_color_pipeline_cap = drmSetClientCap(drm->fd, "
                                 "DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE, 1) == 0;")
        logged = self.drm.index('wlr_log(WLR_INFO, "Odin DRM odin_color_pipeline_reset_v2:')
        sampled = self.drm.index("get_drm_prop(drm->fd, id, props.color_pipeline, &pipeline)"
                                 " && pipeline != 0) { drm->odin_stale_color_pipeline = true;")
        self.assertLess(negotiated, enabled)
        self.assertLess(enabled, logged)
        self.assertLess(logged, sampled)
        for name in ("color_pipeline_cap", "takeover_clean_done", "stale_color_pipeline"):
            self.assertIn("bool odin_" + name + ";", self.images["include/backend/drm/drm.h"])

    def test_reset_sweeps_all_planes_preserves_live_bindings(self):
        a = self.atomic
        self.assertIn("if (prop != 0) { atomic_add(atom, id, prop, value);", a)
        self.assertIn("i < drm->num_planes; i++) { struct wlr_drm_plane *p = &drm->planes[i]; "
                      "odin_add_if_present(atom, p->id, p->props.color_pipeline, 0); "
                      "if (off || !odin_plane_in_use(state, p)) {", a)
        for field, value in (("crtc_id", "0"), ("fb_id", "0"), ("rotation", "DRM_MODE_ROTATE_0")):
            self.assertIn(f"odin_add_if_present(atom, p->id, p->props.{field}, {value});", a)
        self.assertIn("s->active && (plane == conn->crtc->primary || (plane == conn->crtc->cursor "
                      "&& drm_connector_is_cursor_visible(conn)))", a)
        self.assertIn("odin_clean_planes(&off, drm, state, true);", a)
        self.assertIn("odin_clean_planes(&atom, drm, state, false);", a)

    def test_atomic_probe_clears_live_flags_and_cannot_add_nonblock(self):
        a = self.atomic
        self.assertIn("if (test_only) { flags &= ~(DRM_MODE_PAGE_FLIP_EVENT | "
                      "DRM_MODE_PAGE_FLIP_ASYNC); flags |= DRM_MODE_ATOMIC_TEST_ONLY; }", a)
        guard = "if (state->nonblock && !takeover && !test_only) { flags |= DRM_MODE_ATOMIC_NONBLOCK; }"
        self.assertIn(guard, a)
        self.assertEqual(a.count("flags |= DRM_MODE_ATOMIC_NONBLOCK;"), 1)
        self.assertLess(a.index(guard), a.index("ok = atomic_commit(&atom, drm, state, page_flip, flags);"))

    def test_live_preflight_has_isolated_blocking_event_free_state(self):
        d = self.drm
        start = d.index("bool preflight_failed = false;")
        end = d.index("int commit_errno = errno;", start)
        pre = d[start:end]
        for step in ("if (!test_only && (state->committed & OUTPUT_ODIN_ROTATION)) {",
                     "struct wlr_drm_connector_state test_conn = pending;",
                     "struct wlr_drm_device_state test_dev = pending_dev;",
                     "test_dev.connectors = &test_conn; test_dev.nonblock = false;",
                     "uint32_t test_flags = flags & ~(DRM_MODE_PAGE_FLIP_EVENT | "
                     "DRM_MODE_PAGE_FLIP_ASYNC); errno = 0; preflight_failed = "
                     "!drm_commit(drm, &test_dev, test_flags, true);",
                     "if (!preflight_failed) { errno = 0; ok = drm_commit(drm, &pending_dev, flags, test_only); }"):
            self.assertIn(step, pre)
        self.assertNotIn("goto", pre)
        self.assertNotIn("return", pre)
        self.assertNotIn("schedule_frame", pre)
        self.assertNotIn("drm_commit(drm, &pending_dev, flags, true)", d)

    def test_one_bounded_failure_budget_before_rescheduling(self):
        d = self.drm
        start = d.index("int commit_errno = errno;", d.index("bool preflight_failed = false;"))
        b = d[start:d.index("out: drm_connector_state_finish", start)]
        self.assertIn("if (!ok && !test_only && (state->committed & OUTPUT_ODIN_ROTATION) && "
                      "conn->crtc && conn->crtc->primary) {", b)
        self.assertIn("bool transient = !preflight_failed && (commit_errno == EBUSY || "
                      "commit_errno == EAGAIN); unsigned limit = transient ? 8 : 3; "
                      "if (++primary->odin_fail_streak >= limit) { primary->odin_cooldown_until_ns = "
                      "odin_monotonic_ns() + 5000000000ULL; primary->odin_fail_streak = 0;", b)
        self.assertEqual(b.count("wlr_output_schedule_frame(&conn->output);"), 1)
        self.assertLess(b.index("odin_cooldown_until_ns ="), b.index("wlr_output_schedule_frame"))
        self.assertIn("if (odin_monotonic_ns() < primary->odin_cooldown_until_ns) { return false; }", d)
        self.assertIn("if (state->primary_viewport.odin_rotation != 0) { "
                      "crtc->primary->odin_fail_streak = 0; crtc->primary->odin_cooldown_until_ns = 0; }", d)
        self.assertEqual(d.count("crtc->primary->odin_fail_streak = 0;"), 1)

    def test_commit_errno_survives_logging_and_rollback(self):
        a, d = self.atomic, self.drm
        self.assertIn("if (ret != 0) { int commit_errno = errno;", a)
        self.assertIn("free(flags_str); errno = commit_errno; return false;", a)
        self.assertIn("ok = atomic_commit(&atom, drm, state, page_flip, flags); "
                      "commit_errno = errno; atomic_finish(&atom);", a)
        self.assertIn("if (!ok) { errno = commit_errno; } return ok;", a)
        self.assertIn("bool ok = drm->iface->commit(drm, state, page_flip, flags, test_only); "
                      "int commit_errno = errno;", d)
        self.assertIn("drm_page_flip_destroy(page_flip); } if (!ok) { errno = commit_errno; } return ok;", d)

    def test_distinct_blocking_off_then_modeset_on(self):
        a = self.atomic
        self.assertIn("i < drm->num_crtcs; i++) { odin_clean_crtc(&off, &drm->crtcs[i], true);", a)
        for prop in ("active", "mode_id", "ctm", "degamma_lut", "gamma_lut"):
            self.assertIn(f"odin_add_if_present(atom, crtc->id, crtc->props.{prop}, 0);", a)
        self.assertIn("odin_add_if_present(&off, conn->id, conn->props.crtc_id, 0);", a)
        self.assertIn("atomic_commit(&off, drm, state, NULL, DRM_MODE_ATOMIC_ALLOW_MODESET);", a)
        self.assertIn("bool reset = takeover && drm->odin_stale_color_pipeline;", a)
        self.assertIn("bool modeset = state->modeset || reset;", a)
        self.assertIn("drm_atomic_connector_prepare(&state->connectors[i], modeset)", a)
        self.assertIn("if (modeset) { flags |= DRM_MODE_ATOMIC_ALLOW_MODESET;", a)
        self.assertIn("atomic_add(atom, crtc->id, crtc->props.active, active);", a)
        self.assertIn("atomic_add(atom, crtc->id, crtc->props.gamma_lut, state->gamma_lut);", a)
        reset_at = a.index("if (atom.failed || (reset && !odin_reset_stale(drm, state)))")
        self.assertLess(reset_at, a.index("ok = atomic_commit(&atom, drm, state, page_flip, flags);"))

    def test_one_shot_only_after_a_successful_real_frame(self):
        a = self.atomic
        self.assertIn("bool takeover = !test_only && !drm->odin_takeover_clean_done && "
                      "odin_can_take_over(drm, state);", a)
        for guard in ("!has_active", "drm->crtcs[i].lease", "conn->lease", "!included"):
            self.assertIn("if (" + guard + ") { return false;", a)
        self.assertIn("if (ok && takeover) { drm->odin_takeover_clean_done = true; "
                      "drm->odin_stale_color_pipeline = false;", a)
        self.assertEqual(a.count("drm->odin_takeover_clean_done = true;"), 1)
        self.assertLess(a.index("ok = atomic_commit(&atom, drm, state, page_flip, flags);"),
                        a.index("drm->odin_takeover_clean_done = true;"))


if __name__ == "__main__":
    unittest.main()
