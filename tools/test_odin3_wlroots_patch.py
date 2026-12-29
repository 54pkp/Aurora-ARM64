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



class NativeTearLeaseTests(unittest.TestCase):
    """Test the packaged postimage, never connect to an IPC socket or a device."""
    @classmethod
    def setUpClass(cls):
        cls.parts = {}
        for name in ("presentation", "odin-native-color"):
            raw = (PATCH.parent / ("sway-1.12-" + name + ".patch")).read_bytes()
            cls.parts[name] = parse_patch(b"".join(s for s in raw.splitlines(True)
                                                   if not s.startswith(b"diff --git ")))
        cls.native = cls.parts["odin-native-color"]
        cls.ipc = cls.native["sway/ipc-server.c"]
        cls.output = cls.native["sway/desktop/output.c"]
        cls.presentation = cls.parts["presentation"]["sway/ipc-json.c"]

    def func(self, name):
        signature = re.search(r"(?m)^(?:static )?(?:bool |void |uint64_t |struct wlr_surface \*)" + name + r"\([^;{}]*\) \{", self.ipc)
        self.assertIsNotNone(signature, name)
        return compact_c(self.ipc[signature.end():].split("\n}", 1)[0])

    def test_original_peer_and_bind_authority_precede_tear(self):
        req = self.func("odin_request")
        gate, hdr = req.split('if (!odin_color.enabled) { return false; }', 1)
        for token in ("!odin_color.enabled && !odin_sdr.enabled", "SO_PEERCRED",
                      "peer.uid != geteuid()", "getppid() != odin_color.supervisor"):
            self.assertIn(token, gate)
        order = ['"OWNER "', 'peer.pid != odin_color.owner', '!odin_alive(&odin_color.app_watch)',
                 '"TEAR1 "', '!odin_fields(buf + 6, 7, v)', 'odin_tear_grant(client, v, false)',
                 '"CLEAR"', '"BIND "', 'odin_watch_pid(&odin_color.game_watch',
                 'odin_color.birth = v[2]', 'odin_color.binding = client']
        self.assertEqual(sorted(map(hdr.index, order)), list(map(hdr.index, order)))
        for token in ("*p < '1'", "*p > '9'", "strtoull(p, &end, 10)", "errno || *end !="):
            self.assertIn(token, self.func("odin_fields"))
        for token in ("size > 160", "strlen(buf) != size", "getppid() != odin_color.supervisor"):
            self.assertIn(token, req)

    def test_all_seven_wire_values_bound_and_fresh(self):
        grant = self.func("odin_tear_grant")
        contract = re.findall(r"v\[(\d)\] != (?:\(uint64_t\))?odin_color\.(\w+)", grant)
        self.assertEqual(contract, list(zip("012345", ("app_id", "game", "birth", "dev",
                                                       "ino", "view_id"))))
        for guard in ("odin_tear.client ||", "client == odin_color.control",
                      "client == odin_color.binding", "!v[6]", "!odin_open(client)"):
            self.assertIn(guard, grant[:grant.index("return false;")])
        hdr_condition = grant.split("} else if (!odin_color.binding", 1)[1].split("return false;", 1)[0]
        self.assertIn("v[6] <= odin_tear.last_ticket", hdr_condition)
        self.assertEqual(len(re.findall(r"v\[\d\] != (?:\(uint64_t\))?odin_color\.", hdr_condition)), 6)
        self.assertIn("odin_tear.last_ticket = odin_tear.ticket = v[6]", grant)
        self.assertNotIn("last_ticket =", self.func("odin_tear_revoke"))

    def test_one_request_one_positive_json_preserves_incumbent(self):
        ipc = compact_c(self.ipc)
        self.assertIn("const bool first = !client->odin_seen; client->odin_seen = true;", ipc)
        self.assertIn("if (client->odin_tear_only || client->odin_tear_owner_only) { ipc_client_disconnect(client);", ipc)
        self.assertIn("if (tear && first) { client->odin_tear_only = true; }", ipc)
        self.assertIn("if (!ok && !tear)", ipc)
        self.assertIn(r'"[{\"success\":true,\"ticket\":%" PRIu64 "}]"', ipc)
        self.assertIn("n <= 0 || (size_t)n >= sizeof(reply)", ipc)
        self.assertIn("char reply[128]", ipc)
        self.assertLess(len('[{"success":true,"ticket":18446744073709551615}]'), 128)

    def test_native_single_view_and_no_hint_or_global_writes(self):
        target = self.func("odin_tear_target")
        for guard in ("!out->allow_tearing", "!server.session->active", "!wlr_output_is_drm",
                      "ipc_odin_game_surface(out", "v->type != SWAY_VIEW_XDG_SHELL",
                      "TEARING_WINDOW_HINT", "TEARING_OVERRIDE_TRUE",
                      "root_for_each_container(odin_tear_count_views", "matches == 1"):
            self.assertIn(guard, target)
        existing = self.func("ipc_odin_game_surface")
        for guard in ("odin_open(odin_color.control)", "odin_open(odin_color.binding)",
                      "odin_alive(&odin_color.app_watch)", "odin_alive(&odin_color.game_watch)",
                      "odin_current_surface(out, odin_color.game, odin_color.owner"):
            self.assertIn(guard, existing)
        scene = self.func("odin_current_surface")
        for guard in ("seat_get_focus", "focused_surface != con->view->surface",
                      "odin_matches_view_for", "odin_scope_for(game, owner, app, dev, ino)",
                      "odin_menu_active()", "root->outputs->length != 1",
                      "strcmp(out->wlr_output->name, \"DSI-1\")",
                      "server.session_lock.lock", "seat->has_exclusive_layer",
                      "con->view->saved_surface_tree", "!visible.seen || visible.other"):
            self.assertIn(guard, scene)
        self.assertNotRegex(compact_c(self.ipc + self.output),
                            r"->(?:tearing_hint|tearing_mode|allow_tearing)\s*=(?!=)")

    def test_root_buffer_selected_and_output_policy_preserved(self):
        candidate = self.func("ipc_odin_tear_candidate")
        for required in ("!odin_tear_live(out) || !odin_tear.surface",
                         "struct odin_visible vis = { .surface = odin_tear.surface };",
                         "WLR_OUTPUT_STATE_BUFFER",
                         "WLR_PRIVATE.prev_scanout", "!vis.seen || vis.other || !vis.root_buffer",
                         "cb->source->n_locks > 0", "buffer == state->buffer ? odin_tear.ticket : 0"):
            self.assertIn(required, candidate)
        self.assertIn("if (ss->surface == visible->surface) { visible->root_buffer = buffer->buffer;",
                      self.func("odin_buffer"))
        paint = compact_c(self.output)
        order = ["wlr_scene_output_build_state", "ipc_odin_tear_candidate",
                 "if (output_can_tear(output) || tear_ticket)", "wlr_output_test_state",
                 "if (tear_ticket &&", "if (!output_can_tear(output))",
                 "if (!wlr_output_commit_state", "else if (pending.committed & WLR_OUTPUT_STATE_BUFFER)",
                 "ipc_odin_tear_committed"]
        self.assertEqual(list(map(paint.index, order)), sorted(map(paint.index, order)))

    def test_revoke_cannot_modify_color_binding_and_never_rearms(self):
        revoke = self.func("odin_tear_revoke")
        for token in ("ipc_json_set_odin_tear_probe(NULL)", "output_commit.link",
                      "session_active.link", "session_destroy.link", "odin_tear.client = NULL",
                      "odin_tear.surface = NULL", "odin_tear.queued = false",
                      "shutdown(client->fd, SHUT_RDWR)"):
            self.assertIn(token, revoke)
        self.assertNotIn("odin_native_color_clear_binding", revoke)
        self.assertNotIn("odin_color.", revoke)
        for entry in ("ipc_odin_focus_changed", "odin_native_color_clear_binding",
                      "odin_disconnect", "odin_tear_session_changed", "odin_tear_output_commit",
                      "ipc_odin_headroom_topology_changed", "ipc_odin_headroom_fault"):
            self.assertIn("odin_tear_revoke()", self.func(entry))
        self.assertIn("odin_tear_live(out)", self.func("odin_tear_proof"))

    def test_sdr_supervisor_gate_does_not_start_color_or_reuse_owner(self):
        init = self.func("odin_init")
        self.assertIn('getenv("AURORA_ODIN_MANAGED_TEARING")', init)
        self.assertIn('odin_sdr.enabled = !odin_color.enabled && managed && !strcmp(managed, "1")', init)
        self.assertIn("odin_color.supervisor > 1 && geteuid() != 0", init)
        self.assertIn('(!gate || !strcmp(gate, "0")) && !getenv("WLR_ODIN_DSI_HDR")', init)
        req = self.func("odin_request")
        owner = req.split('if (!strncmp(buf, "TEAR_OWNER1 ", 12)) {', 1)[1].split("if (odin_sdr.enabled)", 1)[0]
        for token in ("!odin_sdr.enabled", "!first", "odin_sdr.control", "odin_color.control",
                      "peer.pid != odin_color.supervisor", "!odin_open(client)", "!odin_fields(buf + 12, 1, v)",
                      "v[0] <= 1", "v[0] > INT_MAX", "v[0] == (uint64_t)getpid()",
                      "v[0] == (uint64_t)peer.pid",
                      "!odin_watch_pid(&odin_sdr.owner_watch, v[0], client, peer.pid, 0)",
                      "!odin_sdr.owner_watch.birth", "client->odin_tear_owner_only = true"):
            self.assertIn(token, owner)
        self.assertIn("odin_sdr.owner != (pid_t)v[0] || odin_sdr.owner_birth != odin_sdr.owner_watch.birth", owner)
        self.assertNotIn("odin_color.binding =", owner)
        self.assertNotIn("odin_color.enabled =", owner)
        self.assertNotIn("*granted_ticket =", owner)
        self.assertIn(r'"[{\"success\":true}]"', compact_c(self.ipc))

    def test_sdr_seven_values_and_exact_root_live_without_color_bind(self):
        req = self.func("odin_request")
        branch = req.split("if (odin_sdr.enabled) {", 1)[1].split("if (!odin_color.enabled)", 1)[0]
        for guard in ('strncmp(buf, "TEAR1 ", 6)', "!first", "!odin_sdr.control",
                      "peer.pid != odin_sdr.owner", "!odin_alive(&odin_sdr.owner_watch)",
                      "!odin_open(odin_sdr.control)", "!odin_fields(buf + 6, 7, v)",
                      "!odin_tear_grant(client, v, true)"):
            self.assertIn(guard, branch)
        self.assertNotIn("odin_color.binding", branch)
        grant = self.func("odin_tear_grant")
        self.assertIn("!odin_watch_pid(&odin_sdr.game_watch, v[1], client, 0, v[2])", grant)
        sdr = grant.split("if (sdr) {", 1)[1].split("} else if (!odin_color.binding", 1)[0]
        for guard in ("v[0] > UINT32_MAX", "v[1] <= 1", "v[1] > INT_MAX",
                      "v[6] <= odin_sdr.last_ticket", "!v[2]", "!v[4]", "!v[5]"):
            self.assertIn(guard, sdr)
        for index, field in enumerate(("app_id", "game", "birth", "dev", "ino", "view_id")):
            self.assertIn(f"odin_sdr.{field} = v[{index}]", sdr)
        target = self.func("odin_tear_target")
        for guard in ("!odin_sdr.enabled", "!odin_open(odin_sdr.control)",
                      "!odin_alive(&odin_sdr.owner_watch)", "!odin_alive(&odin_sdr.game_watch)",
                      "odin_current_surface(out, odin_sdr.game, odin_sdr.owner, odin_sdr.app_id, odin_sdr.view_id, odin_sdr.dev, odin_sdr.ino, true)"):
            self.assertIn(guard, target)
        self.assertIn("if (native) { return false; }", self.func("odin_matches_view_for"))
        self.assertIn("st.st_dev == dev && st.st_ino == ino", self.func("odin_scope_for"))
        self.assertIn("pid == game && uid == geteuid()", self.func("odin_matches_view_for"))
        self.assertIn("odin_tear_target(out) != odin_tear.surface", self.func("odin_tear_live"))
        self.assertIn("ipc_odin_tear_candidate(output, &pending)", compact_c(self.output))
        self.assertNotIn("ipc_odin_tear_candidate(output, opts.odin_native_game_surface", compact_c(self.output))

    def test_sdr_teardown_and_ticket_proof_are_independent(self):
        disconnect = self.func("odin_disconnect").split("if (client == odin_sdr.control)", 1)[1].split("if (client == odin_color.control)", 1)[0]
        self.assertIn("odin_tear_revoke()", disconnect)
        self.assertIn("odin_unwatch(&odin_sdr.owner_watch)", disconnect)
        self.assertNotIn("odin_color.", disconnect)
        revoke = self.func("odin_tear_revoke")
        for guard in ("wl_list_remove(&odin_sdr.unmap.link)", "wl_list_remove(&odin_sdr.destroy.link)",
                      "odin_unwatch(&odin_sdr.game_watch)", "odin_tear.sdr = false"):
            self.assertIn(guard, revoke)
        self.assertIn("odin_tear_revoke()", self.func("odin_sdr_surface_gone"))
        self.assertIn("wl_signal_add(&surface->events.unmap, &odin_sdr.unmap)", self.func("odin_tear_grant"))
        self.assertIn("wl_signal_add(&surface->events.destroy, &odin_sdr.destroy)", self.func("odin_tear_grant"))
        self.assertIn("if (!odin_tear.sdr) { odin_tear_revoke(); }", self.func("odin_native_color_clear_binding"))
        self.assertIn("odin_sdr.last_ticket = odin_tear.ticket = v[6]", self.func("odin_tear_grant"))

    def test_source_present_predicate_rejects_every_missing_witness(self):
        present = self.func("ipc_odin_tear_present")
        same = re.search(r"bool same = (.*?);", present).group(1).split(" && ")
        verify = re.search(r"odin_tear.proven_ns = (.*?) \? ns : 0;", present).group(1).split(" && ")
        expected = {"odin_tear.queued", "e->output == out->wlr_output",
                    "e->commit_seq == odin_tear.queued_seq", "e->commit_seq == out->wlr_output->commit_seq",
                    "physical", "e->presented", "(e->flags & needed) == needed",
                    "ns > odin_tear.granted_ns", "ns >= odin_tear.queued_after_ns"}
        guards = same + [atom for atom in verify if atom != "same"]
        self.assertIn("same", verify)
        self.assertEqual(set(guards), expected)
        self.assertEqual(len(guards), len(expected))
        for rejected in (None, *expected):
            values = {atom: atom != rejected for atom in expected}
            values["same"] = all(values[atom] for atom in same)
            self.assertEqual(all(values[atom] for atom in verify), rejected is None)
        self.assertIn("odin_tear.queued = false;", present)
        self.assertIn("WLR_OUTPUT_PRESENT_ZERO_COPY", present)
        proof = self.func("odin_tear_proof")
        self.assertIn("ns == odin_tear.proven_ns", proof)
        self.assertIn("seq == odin_tear.proven_seq", proof)
        emitted = compact_c(self.presentation)
        self.assertIn('json_object_new_boolean(!(flip.flags & WLR_OUTPUT_PRESENT_VSYNC))', emitted)
        self.assertIn('if (ticket) { json_object_object_add(sample, "ticket"', emitted)
        self.assertIn('flip.seq != output->wlr_output->commit_seq', emitted)

    def test_pinned_sway_both_patch_chains_without_writing(self):
        import hashlib
        import os
        import tarfile

        archive = os.environ.get("AURORA_QA_SWAY_ARCHIVE")
        if not archive:
            self.skipTest("set AURORA_QA_SWAY_ARCHIVE to the already-local pinned Sway source")
        archive = Path(archive)
        self.assertEqual(hashlib.sha256(archive.read_bytes()).hexdigest(),
                         "ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676")
        initial = ("text-input", "presentation", "titleless-stack", "odin-menu")
        tails = (("odin-native-color",),
                 ("game-capture", "game-input", "game-scaling", "live-output", "odin-sdr-tear"))
        with tarfile.open(archive, "r:gz") as tar:
            for tail in tails:
                files = {}
                for name in initial + tail:
                    if name == "odin-sdr-tear":
                        # No SDR IPC lease in the old eight-layer baseline.
                        base_paint = b"".join(files["sway/desktop/output.c"])
                        self.assertNotIn(b"ipc_odin_tear_candidate", base_paint)
                        for call in (b"odin_queue(", b"odin_live_queue(", b"odin_scaling_prepare(output)"):
                            self.assertIn(call, base_paint)
                    lines = (PATCH.parent / ("sway-1.12-" + name + ".patch")).read_bytes()
                    lines = lines.replace(b"\r\n", b"\n").splitlines(keepends=True)
                    i = 0
                    while i < len(lines):
                        if not lines[i].startswith(b"--- "):
                            i += 1
                            continue
                        old, new = lines[i][4:].strip(), lines[i + 1][4:].strip()
                        path = new.removeprefix(b"b/").decode()
                        if path not in files:
                            src = "sway-88869399f421d9180dd8b6ed0b5a1f4a3585d252/" + path
                            files[path] = ([] if old == b"/dev/null"
                                           else tar.extractfile(src).read().splitlines(True))
                        orig, post, pos = files[path], [], 0
                        i += 2
                        while i < len(lines) and lines[i].startswith(b"@@ "):
                            m = HUNK.fullmatch(lines[i].decode().rstrip("\n"))
                            self.assertIsNotNone(m, (name, path))
                            a, n = int(m[1]), int(m[2] or 1)
                            b, k = int(m[3]), int(m[4] or 1)
                            start, dest = a - bool(n), b - bool(k)
                            i += 1
                            before, after = [], []
                            while len(before) < n or len(after) < k:
                                line = lines[i]
                                i += 1
                                self.assertIn(line[:1], (b" ", b"+", b"-"))
                                if line[:1] != b"+":
                                    before.append(line[1:])
                                if line[:1] != b"-":
                                    after.append(line[1:])
                            self.assertEqual((len(before), len(after)), (n, k))
                            self.assertGreaterEqual(start, pos)
                            self.assertTrue(orig[start:start + n] == before, (name, path, a))
                            post.extend(orig[pos:start])
                            self.assertEqual(len(post), dest, (name, path, b))
                            post.extend(after)
                            pos = start + n
                        files[path] = post + orig[pos:]
                paint = b"".join(files["sway/desktop/output.c"])
                self.assertIn(b"ipc_odin_tear_committed(output", paint)
                ipc = b"".join(files["sway/ipc-server.c"])
                self.assertIn(b'"TEAR_OWNER1 "', ipc)
                self.assertIn(b'"TEAR1 "', ipc)
                self.assertEqual(b"odin_color.binding" in ipc, tail == ("odin-native-color",))
                if tail[-1] == "odin-sdr-tear":
                    # Both grant and fallback remain inside the same actual scene commit.
                    submit = paint.split(b"static int output_repaint_timer_handler(void *data) {", 1)[1]
                    steps = [b"odin_scaling_prepare(output)", b"wlr_scene_output_build_state",
                             b"ipc_odin_tear_candidate(output, &pending)", b"wlr_output_test_state",
                             b"output->live_submit_buffer = pending.buffer", b"if (tear_ticket &&",
                             b"if (!wlr_output_commit_state", b"ipc_odin_tear_committed(output",
                             b"odin_queue(&output->odin", b"odin_scaling_commit(output, true)",
                             b"output->live_submit_buffer = NULL"]
                    self.assertEqual(list(map(submit.index, steps)), sorted(map(submit.index, steps)))
                    self.assertNotIn(b"ipc_odin_headroom", paint)



class DefaultRotationTearTests(unittest.TestCase):
    """The ninth layer is a native SDR lease, not the native-color experiment."""

    @classmethod
    def setUpClass(cls):
        def parts(layer):
            raw = (PATCH.parent / ("sway-1.12-" + layer + ".patch")).read_bytes()
            return parse_patch(b"".join(line for line in raw.splitlines(True)
                                        if not line.startswith(b"diff --git ")))
        cls.default = parts("odin-sdr-tear")
        cls.signed = parts("odin-native-color")["sway/ipc-server.c"]
        cls.ipc = cls.default["sway/ipc-server.c"]

    def body(self, source, name):
        match = re.search(r"(?m)^(?:static )?(?:bool |void |uint64_t |struct wlr_surface \*)"
                          + name + r"\([^;{}]*\) \{", source)
        self.assertIsNotNone(match, name)
        return compact_c(source[match.end():].split("\n}", 1)[0])

    def test_same_peer_identity_pidfd_scope_and_real_present_witnesses(self):
        # These shared signed checks must retain identical C tokens. In particular
        # an owner ACK or a successful wl_output commit is not a presented flip.
        for name in ("odin_watch_pid", "odin_alive", "odin_fields", "odin_scope_for",
                     "odin_open", "odin_buffer", "odin_tear_live", "odin_tear_ns",
                     "odin_tear_output_commit", "odin_tear_session_changed",
                     "odin_tear_proof", "odin_sdr_surface_gone",
                     "ipc_odin_tear_candidate", "ipc_odin_tear_committed", "ipc_odin_tear_present"):
            with self.subTest(name=name):
                self.assertEqual(self.body(self.ipc, name), self.body(self.signed, name))

    def test_only_managed_sdr_parent_and_child_can_acquire(self):
        init = self.body(self.ipc, "odin_init")
        self.assertEqual(set(re.findall(r'getenv\("([^"]+)"\)', init)),
                         {"AURORA_ODIN_MANAGED_TEARING", "WLR_ODIN_DSI_NATIVE_HDR", "WLR_ODIN_DSI_HDR"})
        for gate in ('managed && !strcmp(managed, "1")', '(!gate || !strcmp(gate, "0"))',
                     '!getenv("WLR_ODIN_DSI_HDR")', 'odin_sdr.supervisor > 1 && geteuid() != 0'):
            self.assertIn(gate, init)
        req = self.body(self.ipc, "odin_request")
        owner, game = req.split('if (strncmp(buf, "TEAR1 ", 6)', 1)
        for guard in ("size > 160 || strlen(buf) != size", "getppid() != odin_sdr.supervisor",
                      "SO_PEERCRED", "length != sizeof(peer) || peer.uid != geteuid()",
                      'if (!strncmp(buf, "TEAR_OWNER1 ", 12))', "!first || odin_sdr.control",
                      "peer.pid != odin_sdr.supervisor || !odin_open(client)",
                      "!odin_fields(buf + 12, 1, v)", "v[0] == (uint64_t)peer.pid",
                      "!odin_watch_pid(&odin_sdr.owner_watch, v[0], client, peer.pid, 0)",
                      "!odin_sdr.owner_watch.birth",
                      "odin_sdr.owner_birth != odin_sdr.owner_watch.birth"):
            self.assertIn(guard, owner)
        self.assertNotIn("*granted_ticket =", owner)
        for guard in ("!first || !odin_sdr.control", "peer.pid != odin_sdr.owner",
                      "!odin_alive(&odin_sdr.owner_watch)", "!odin_open(odin_sdr.control)",
                      "!odin_fields(buf + 6, 7, v)", "!odin_tear_grant(client, v)"):
            self.assertIn(guard, game)
        self.assertIn("*granted_ticket = v[6]", game)
        text = compact_c(self.ipc)
        self.assertIn("if (client->odin_private_only || (native && (!odin_sdr.enabled", text)
        self.assertIn("client->odin_private_only = true;", text)
        self.assertIn(r'"[{\"success\":true,\"ticket\":%" PRIu64 "}]"', text)

    def test_fresh_game_single_native_root_and_atomic_revoke(self):
        grant = self.body(self.ipc, "odin_tear_grant")
        for guard in ("odin_tear.client || client == odin_sdr.control", "v[0] > UINT32_MAX",
                      "v[1] <= 1 || v[1] > INT_MAX", "v[6] <= odin_sdr.last_ticket",
                      "!odin_watch_pid(&odin_sdr.game_watch, v[1], client, 0, v[2])",
                      "odin_sdr.app_id = v[0]", "odin_sdr.game = v[1]", "odin_sdr.dev = v[3]",
                      "odin_sdr.ino = v[4]", "odin_sdr.view_id = v[5]",
                      "odin_sdr.last_ticket = odin_tear.ticket = v[6]",
                      "wl_signal_add(&surface->events.unmap", "wl_signal_add(&surface->events.destroy"):
            self.assertIn(guard, grant)
        self.assertLess(grant.index("if (!surface ||"), grant.index("odin_tear.client = client"))
        self.assertLess(grant.index("odin_tear.client = client"), grant.index("ipc_json_set_odin_tear_probe"))
        target = self.body(self.ipc, "odin_tear_target")
        for token in ("!out->allow_tearing", "!server.session->active", "!wlr_output_is_drm",
                      "!odin_open(odin_sdr.control)", "!odin_alive(&odin_sdr.owner_watch)",
                      "!odin_alive(&odin_sdr.game_watch)", "odin_current_surface(out, odin_sdr.game",
                      "v->type != SWAY_VIEW_XDG_SHELL", "v->surface != surface", "matches == 1"):
            self.assertIn(token, target)
        scene = self.body(self.ipc, "odin_current_surface")
        for token in ("odin_menu_active()", "server.session_lock.lock", "root->outputs->length != 1",
                      "seat_get_focus(seat)", "focused_surface != con->view->surface",
                      "odin_scope_for(game, owner, app, dev, ino)", "visible.other"):
            self.assertIn(token, scene)
        self.assertIn("pid == game && uid == geteuid()", self.body(self.ipc, "odin_matches_view_for"))
        revoke = self.body(self.ipc, "odin_tear_revoke")
        for token in ("ipc_json_set_odin_tear_probe(NULL)", "odin_unwatch(&odin_sdr.game_watch)",
                      "odin_sdr.unmap.link", "odin_sdr.destroy.link", "odin_tear.output_commit.link",
                      "odin_tear.session_active.link", "odin_tear.session_destroy.link",
                      "odin_tear.surface = NULL", "odin_tear.queued = false", "shutdown(client->fd, SHUT_RDWR)"):
            self.assertIn(token, revoke)
        self.assertNotIn("last_ticket =", revoke)
        self.assertIn("odin_unwatch(&odin_sdr.owner_watch)", self.body(self.ipc, "odin_disconnect"))
        for p, calls in (("sway/input/seat.c", 3), ("sway/odin_menu.c", 2),
                         ("sway/tree/output.c", 2), ("sway/desktop/output.c", 1)):
            self.assertEqual(compact_c(self.default[p]).count("ipc_odin_tear_invalidate();"), calls, p)

    def test_rotation_applies_only_the_independent_layer_after_live_output(self):
        self.assertEqual(set(self.default), {"include/sway/ipc-server.h", "sway/ipc-server.c",
                         "sway/input/seat.c", "include/sway/odin_menu.h", "sway/odin_menu.c",
                         "sway/tree/output.c", "sway/desktop/output.c"})
        delta = compact_c(" ".join(self.default.values()))
        for banned in ("odin_color.", "odin_headroom", "SWAY_VIEW_XWAYLAND", "ipc_odin_game_surface",
                       "wlr_output_state_set_enabled", "wlr_output_state_set_mode", "setenv("):
            self.assertNotIn(banned, delta)
        self.assertNotRegex(delta, r"->(?:tearing_hint|tearing_mode|allow_tearing)\s*=(?!=)")
        paint = compact_c(self.default["sway/desktop/output.c"])
        self.assertIn("if (output_can_tear(output) || tear_ticket)", paint)
        self.assertIn("if (tear_ticket && (!pending.tearing_page_flip || ipc_odin_tear_candidate(", paint)
        self.assertIn("if (!output_can_tear(output)) { pending.tearing_page_flip = false; }", paint)
        self.assertIn("ipc_odin_tear_present(output, output_event, physical)", paint)
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/odin3-rotation.yml").read_text()
        self.assertNotIn("sway-1.12-odin-native-color.patch", workflow)
        self.assertIn("      - packaging/odin3/experiments/sway-1.12-odin-sdr-tear.patch\n", workflow)
        final_layer = 'patch --batch --forward --fuzz=0 -p1 -d "sway-$SWAY_REV" < "$sdr_tear_patch"'
        self.assertEqual(workflow.count(final_layer), 1)
        self.assertLess(workflow.index('tee live-output-apply.log'), workflow.index(final_layer))
        self.assertLess(workflow.index('sdr-tear-apply.log; then exit 1'), workflow.index("meson setup sway-build"))
        self.assertIn("grep -aFq 'AURORA_ODIN_MANAGED_TEARING' \"$name/sway\"", workflow)


class NativeMenuGlassTests(unittest.TestCase):
    """Archived source contract only; no GPU, scanout, device or screenshots."""

    @classmethod
    def setUpClass(cls):
        import hashlib
        import tarfile

        cls.sway = parse_patch(b"".join(
            line for line in (PATCH.parent / "sway-1.12-odin-native-color.patch").read_bytes().splitlines(True)
            if not line.startswith(b"diff --git ")))
        archive = PATCH.parent / "vendor" / "wlroots-0.20.2.tar.gz"
        assert hashlib.sha256(archive.read_bytes()).hexdigest() == (
            "972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343")
        cls.wlr = {}
        # Like the pinned Sway test, apply the actual pair strictly in memory.
        # Include newly-created private helpers, without relaxing zero fuzz.
        with tarfile.open(archive, "r:gz") as tar:
            for patch in (PATCH, PATCH.parent / "wlroots-0.20.2-dsi-hdr.patch"):
                lines = patch.read_bytes().splitlines(True)
                i = 0
                while i < len(lines):
                    if not lines[i].startswith(b"--- "):
                        i += 1
                        continue
                    old, new = lines[i][4:].strip(), lines[i + 1][4:].strip()
                    path = new.removeprefix(b"b/").decode()
                    if path not in cls.wlr:
                        cls.wlr[path] = ([] if old == b"/dev/null" else
                                         tar.extractfile("wlroots-0.20.2/" + path).read().splitlines(True))
                    orig, post, pos = cls.wlr[path], [], 0
                    i += 2
                    while i < len(lines) and lines[i].startswith(b"@@ "):
                        m = HUNK.fullmatch(lines[i].decode().rstrip("\n"))
                        assert m, (patch.name, path)
                        a, n = int(m[1]), int(m[2] or 1)
                        b, k = int(m[3]), int(m[4] or 1)
                        start, dest = a - bool(n), b - bool(k)
                        i += 1
                        before, after = [], []
                        while len(before) < n or len(after) < k:
                            line = lines[i]
                            i += 1
                            assert line[:1] in (b" ", b"+", b"-")
                            if line[:1] != b"+":
                                before.append(line[1:])
                            if line[:1] != b"-":
                                after.append(line[1:])
                        assert (len(before), len(after)) == (n, k)
                        assert start >= pos and orig[start:start + n] == before, (patch.name, path, a)
                        post.extend(orig[pos:start])
                        assert len(post) == dest, (patch.name, path, b)
                        post.extend(after)
                        pos = start + n
                    cls.wlr[path] = post + orig[pos:]
        cls.wlr = {p: b"".join(lines).decode() for p, lines in cls.wlr.items()}

    def test_live_grant_and_exact_scene_only(self):
        menu = compact_c(self.sway["sway/odin_menu.c"])
        proof = menu.split("bool odin_menu_glass_surfaces(", 1)[1].split(
            "struct sway_layer_surface *odin_menu_candidate(", 1)[0]
        self.assertIn("*game = *menu = NULL", proof)
        for guard in ("!nav->used", "!nav->mapped", "nav->revoked",
                      "nav->layer->output != output", "!front->mapped",
                      "front == nav->game", "wlr_surface_get_root_surface(front) != front",
                      "wl_resource_get_client(front->resource) != client",
                      "peer(client) != nav->owner", "!odin_menu_trusted(client)",
                      "ineligible(nav)", "!in_scope(nav)"):
            self.assertIn(guard, proof)
        self.assertNotIn("odin_menu_accepts(", proof)
        self.assertLess(proof.index("!in_scope(nav)"), proof.index("*game = nav->game"))
        self.assertIn("wlr_output_schedule_frame(output->wlr_output)",
                      menu.split("static void revoke_menu(", 1)[1].split("bool odin_menu_glass_surfaces(", 1)[0])
        paint = compact_c(self.sway["sway/desktop/output.c"])
        self.assertLess(paint.index("odin_menu_glass_surfaces(output,"),
                        paint.index("wlr_scene_output_build_state("))
        scene = compact_c(self.wlr["types/scene/wlr_scene.c"])
        guard = scene.split("static struct wlr_scene_node *odin_menu_glass_base(", 1)[1].split(
            "static struct wlr_scene_node *odin_hdr_base(", 1)[0]
        for token in ("count != 2", "game == menu", "!wlr_renderer_is_vk(",
                      "!game->mapped", "!menu->mapped", "front_surface->surface != menu",
                      "back_surface->surface != game", "back->primary_output != data->output",
                      "front->primary_output != data->output", "back->opacity != 1.0f",
                      "list[1].x != data->logical.x", "list[1].y != data->logical.y",
                      "width != data->logical.width", "height != data->logical.height",
                      "pixman_region32_contains_rectangle", "!wlr_fbox_equal(&back->src_box, &whole)",
                      "!wlr_buffer_get_dmabuf(back->buffer, &fb)", "WLR_COLOR_NAMED_PRIMARIES_SRGB",
                      "return list[1].node;"):
            self.assertIn(token, guard)
        self.assertEqual(scene.count(".odin_menu_glass = data->odin_menu_glass_base == node"), 1)
        self.assertIn("for (int i = list_len - 1; i >= 0; i--)", scene)

    def test_damage_transition_and_no_hdr_or_direct_scanout_override(self):
        scene = compact_c(self.wlr["types/scene/wlr_scene.c"])
        setup = scene.split("const struct wlr_output_image_description *glass_desc =", 1)[1].split(
            "bool hdr_base = render_data.odin_hdr_base != NULL;", 1)[0]
        for token in ("!render_data.odin_hdr_base", "!options->color_transform",
                      "!scene_output->gamma_lut_color_transform", "WLR_OUTPUT_STATE_LAYERS",
                      "glass_desc->primaries == WLR_COLOR_NAMED_PRIMARIES_SRGB",
                      "glass_desc->transfer_function == WLR_COLOR_TRANSFER_FUNCTION_SRGB",
                      "glass || glass != scene_output->odin_menu_glass_had_base",
                      "wlr_damage_ring_add_whole(", "pending_commit_damage"):
            self.assertIn(token, setup)
        self.assertNotIn("wlr_output_schedule_frame", setup)
        self.assertIn("list_len == 1", scene.split("enum scene_direct_scanout_result scanout_result =", 1)[1])
        self.assertLess(scene.index("const struct wlr_output_image_description *glass_desc"),
                        scene.index("wlr_output_state_set_damage(state, &scene_output->pending_commit_damage)"))
        self.assertNotIn(b"odin_menu_glass", PATCH.read_bytes())
        self.assertNotIn(b"odin_menu_glass", (PATCH.parent / "sway-1.12-odin-sdr-tear.patch").read_bytes())

    def test_current_texture_specialization_and_normalized_spatial_kernel(self):
        p = compact_c(self.wlr["render/vulkan/pass.c"])
        self.assertIn("options->odin_menu_glass && !is_ycbcr && alpha == 1.0f", p)
        self.assertIn("src_box.width == options->texture->width", p)
        self.assertIn("src_box.height == options->texture->height", p)
        self.assertIn(".odin_menu_glass = glass", p)
        renderer = compact_c(self.wlr["render/vulkan/renderer.c"])
        self.assertIn("a->odin_menu_glass != b->odin_menu_glass", renderer)
        self.assertIn("texture_constants[] = { key->texture_transform, key->odin_menu_glass }", renderer)
        shader = compact_c(self.wlr["render/vulkan/shaders/texture.frag"])
        self.assertIn("if (ODIN_MENU_GLASS == 0) { out_color = odin_texture_linear(textureLod(tex, uv, 0)) * data.alpha; return; }", shader)
        self.assertIn("dFdx(uv)", shader)
        self.assertIn("dFdy(uv)", shader)
        self.assertIn("0.5 / vec2(textureSize(tex, 0))", shader)
        self.assertIn("clamp(uv + float(x) * dx + float(y) * dy, edge, vec2(1.0) - edge)", shader)
        self.assertIn("odin_texture_linear(textureLod(tex, tap, 0))", shader)
        self.assertIn("out_color = (sum / 256.0) * data.alpha", shader)
        match = re.search(r"weights\[5\] = float\[5\]\(([^)]+)\)", shader)
        self.assertIsNotNone(match)
        weights = [float(x.strip()) for x in match[1].split(",")]
        kernel = [[x * y / 256 for x in weights] for y in weights]
        self.assertEqual(sum(map(sum, kernel)), 1)
        self.assertEqual(kernel, [row[::-1] for row in kernel[::-1]])
        # Pure scalar checks of the actual selected coefficients: preserve a
        # constant, spread one impulse, and do not simulate gamma-space dimming.
        self.assertAlmostEqual(sum(w * 0.42 for row in kernel for w in row), 0.42)
        self.assertGreater(kernel[2][2], kernel[2][1])
        self.assertGreater(kernel[2][1], 0)
        linear_step = sum(kernel[y][x] for y in range(5) for x in range(2))
        self.assertGreater(linear_step ** (1 / 2.2), linear_step)


if __name__ == "__main__":
    unittest.main()
