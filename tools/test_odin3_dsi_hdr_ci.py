"""Static HDR experiment CI constraints; no build, device or network."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
W = ROOT / ".github/workflows/odin3-dsi-hdr-experimental.yml"
PATCH = ROOT / "packaging/odin3/experiments/wlroots-0.20.2-dsi-hdr.patch"
ROT = ROOT / "packaging/odin3/experiments/wlroots-0.20.2-rotation.patch"


class HdrCiContract(unittest.TestCase):
    def setUp(self):
        self.workflow = W.read_text(encoding="utf-8")
        self.patch = PATCH.read_text(encoding="utf-8")
        self.rotation = ROT.read_text(encoding="utf-8")
        self.rust = (ROOT / "apps/desktop/src/odin_sway/color.rs").read_text(encoding="utf-8")
        self.policy = (ROOT / "tools/test-odin3-dsi-hdr-policy.c").read_text(encoding="utf-8")

    def test_exact_candidate_push_only_and_branch_guard_twice(self):
        branch = "exp/odin3-dsi-hdr-w52cm-9ecd9b0b-slot03"
        self.assertIn(f"\non:\n  push:\n    branches:\n      - {branch}\n\npermissions:", self.workflow)
        self.assertNotRegex(
            self.workflow,
            r"(?m)^  (pull_request|pull_request_target|schedule|workflow_run|workflow_dispatch|repository_dispatch):",
        )
        self.assertIn(f"github.event_name == 'push' && github.ref == 'refs/heads/{branch}'", self.workflow)
        self.assertIn('test "$GITHUB_EVENT_NAME" = push', self.workflow)
        self.assertIn(f'test "$GITHUB_REF" = refs/heads/{branch}', self.workflow)
        self.assertNotRegex(self.workflow, r"\$\{\{\s*secrets\.")

    def test_disposable_private_compile_only(self):
        self.assertIn("permissions:\n  contents: read", self.workflow)
        self.assertIn("persist-credentials: false", self.workflow)
        self.assertIn('scratch="$(mktemp -d "$RUNNER_TEMP/odin-dsi-hdr.XXXXXX")"', self.workflow)
        self.assertIn('prefix="$scratch/private"', self.workflow)
        self.assertIn('--prefix="$prefix" --libdir=lib64', self.workflow)
        self.assertIn('test "$(pkg-config --variable=prefix wlroots-0.20)" = "$prefix"', self.workflow)
        self.assertIn('grep -F "libwlroots-0.20.so => $prefix/lib64/" dependencies', self.workflow)
        # No general release/publish/upload/remote host operations or compositor launch.
        self.assertNotRegex(self.workflow, r"(?im)^\s*[^#\n]*(actions/upload-artifact|gh release|git push|ssh |scp |swaymsg |/dev/dri|systemctl |--privileged)")
        self.assertNotRegex(self.workflow, r'(?m)^\s*(?:LD_LIBRARY_PATH=.* )?"?(?:\./)?(?:sway-build/sway/sway|\$prefix/bin/sway)"?\s')
        self.assertIn("hardware, panel, real scanout and Lab are NOT_RUN", self.workflow)

    def test_both_runtime_gates_remain_opt_in(self):
        self.assertIn('gate == Some("1") && peak == Some("650")', self.rust)
        self.assertIn('std::env::var("WLR_ODIN_DSI_HDR")', self.rust)
        self.assertIn('std::env::var("ARMADA_HDR_NITS")', self.rust)
        self.assertIn('if !dsi_hdr_requested()', self.rust)
        self.assertIn('getenv("WLR_ODIN_DSI_HDR"), *nits = getenv("ARMADA_HDR_NITS")', self.patch)
        self.assertIn('!gate || strcmp(gate, "1") || !nits || strcmp(nits, "650")', self.patch)
        self.assertIn('strcmp(out->name, "DSI-1")', self.patch)
        self.assertIn('!conn->props.colorspace || !conn->props.hdr_output_metadata', self.patch)
        self.assertIn('!conn->hdr_output_metadata', self.patch)
        self.assertIn('unset WLR_ODIN_DSI_HDR ARMADA_HDR_NITS WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK DISPLAY', self.workflow)
        self.assertIn('test -z "${WLR_ODIN_DSI_HDR+x}${ARMADA_HDR_NITS+x}"'.replace("\\$", "$"), self.workflow)


    def test_hdr_uses_committed_exact_120hz_mode_and_refuses_modesets(self):
        self.assertIn("!odin_dsi_mode_ready(out->width, out->height, out->refresh) ||", self.patch)
        self.assertIn("return width == 1080 && height == 1920 && refresh_mhz == 120000;", self.patch)
        self.assertIn("state->committed & (WLR_OUTPUT_STATE_ENABLED | WLR_OUTPUT_STATE_MODE |", self.patch)
        self.assertIn("WLR_OUTPUT_STATE_IMAGE_DESCRIPTION)) || !out->enabled", self.patch)
        self.assertIn("!drm_output_odin_hdr_ready(out, state)", self.patch)
        self.assertIn("!drm_output_odin_hdr_ready(&conn->output, s->base)", self.patch)
        self.assertIn("assert(!odin_dsi_mode_ready(1080, 1920, 119999))", self.patch)

    def test_reset_v2_and_test_only_order_is_preserved(self):
        self.assertIn('bool takeover = !test_only && !drm->odin_takeover_clean_done', self.rotation)
        self.assertIn('if (ok && !test_only)', self.rotation)
        self.assertIn('if (clean_all || !drm->odin_takeover_clean_done)', self.patch)
        self.assertIn('!drm->odin_takeover_clean_done || drm->odin_stale_color_pipeline', self.patch)
        self.assertIn('if (!test_only && (state->committed & (OUTPUT_ODIN_ROTATION | OUTPUT_ODIN_DSI_HDR_LUT)))', self.patch)
        self.assertIn('odin_hdr_bound; // applied only after a successful non-TEST_ONLY commit', self.patch)
        self.assertIn('atom->failed = true;', self.patch)
        self.assertIn('OUTPUT_ODIN_ROTATION | OUTPUT_ODIN_DSI_HDR_LUT', self.patch)

    def test_pins_and_exact_reverse_then_reapply(self):
        for value in ("88869399f421d9180dd8b6ed0b5a1f4a3585d252",
                      "ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676",
                      "972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343"):
            self.assertIn(value, self.workflow)
        self.assertIn('echo "$WLR_SHA  wlr.tar.gz" | sha256sum -c -', self.workflow)
        self.assertIn('echo "$SWAY_SHA  sway.tar.gz" | sha256sum -c -', self.workflow)
        sequence = [
            'strict_patch "$wlr" "$rotation" --forward\n',
            'tree_manifest "$wlr" > rotation-only.manifest',
            'strict_patch "$wlr" "$hdr" --forward\n',
            'tree_manifest "$wlr" > candidate.manifest',
            'meson compile -C wlr-build',
            'meson compile -C sway-build',
            'strict_patch "$wlr" "$hdr" --reverse --dry-run',
            'strict_patch "$wlr" "$hdr" --reverse\n',
            'tree_manifest "$wlr" > reversed.manifest',
            'cmp rotation-only.manifest reversed.manifest',
            'strict_patch "$wlr" "$hdr" --forward --dry-run',
            'strict_patch "$wlr" "$hdr" --forward\n',
            'cmp candidate.manifest reapplied.manifest',
        ]
        pos = 0
        for part in sequence:
            pos = self.workflow.index(part, pos) + len(part)
        self.assertNotIn('"$rotation" --reverse', self.workflow)
        self.assertIn('--fuzz=0 --no-backup-if-mismatch', self.workflow)
        self.assertIn('offset|fuzz|reversed|failed|skipping', self.workflow)

    def test_policy_tests_not_a_lab_or_proof_of_panel(self):
        self.assertIn('"$wlr/tests/odin-dsi-hdr-policy.c"', self.workflow)
        self.assertIn('test-odin3-dsi-hdr-policy.c" -o hdr-policy-reverse', self.workflow)
        self.assertIn('./hdr-policy-original', self.workflow)
        self.assertIn('./hdr-policy-reverse', self.workflow)
        self.assertIn('test_odin3_hdr_report.py', self.workflow)
        self.assertIn('expected[16]', self.policy)
        self.assertIn('assert(!odin_valid_tables(NULL, ODIN_ENTRIES))', self.policy)
        self.assertIn('assert(memcmp(table, original, sizeof(table)) == 0)', self.policy)
        self.assertNotRegex(self.workflow, r"(?m)^\s*[^#\n]*(hdr_lab\.py|test_hdr_lab\.py|odin3-hdr-probe|dsi650-pq\.lut)")


if __name__ == "__main__":
    unittest.main()
