"""Static HDR experiment CI constraints; no build, device or network."""
import hashlib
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
        branch = "exp/odin3-dsi-hdr-w135-5adb9759"
        self.assertIn(f"\non:\n  push:\n    branches:\n      - {branch}\n\npermissions:", self.workflow)
        self.assertNotRegex(
            self.workflow,
            r"(?m)^  (pull_request|pull_request_target|schedule|workflow_run|workflow_dispatch|repository_dispatch):",
        )
        self.assertIn(f"github.event_name == 'push' && github.ref == 'refs/heads/{branch}'", self.workflow)
        self.assertIn('test "$GITHUB_EVENT_NAME" = push', self.workflow)
        self.assertIn(f'test "$GITHUB_REF" = refs/heads/{branch}', self.workflow)
        self.assertNotRegex(self.workflow, r"\$\{\{\s*secrets\.")

    def test_disposable_private_prefix_and_lab_only_artifacts(self):
        self.assertIn("permissions:\n  contents: read", self.workflow)
        self.assertIn("persist-credentials: false", self.workflow)
        self.assertIn('scratch="$(mktemp -d "$RUNNER_TEMP/odin-dsi-hdr.XXXXXX")"', self.workflow)
        self.assertIn('prefix="$scratch/private"', self.workflow)
        self.assertIn('--prefix="$prefix" --libdir=lib64', self.workflow)
        self.assertIn('test "$(pkg-config --variable=prefix wlroots-0.20)" = "$prefix"', self.workflow)
        self.assertIn('grep -F "libwlroots-0.20.so => $prefix/lib64/" dependencies', self.workflow)
        # No release/publish/remote host operations, live Sway IPC, or compositor launch.
        self.assertNotRegex(self.workflow, r"(?im)^\s*[^#\n]*(gh release|git push|ssh |scp |/dev/dri|systemctl |--privileged)")
        self.assertNotRegex(self.workflow, r"(?m)^\s*swaymsg\b")
        # Only isolated, retention-bounded Lab artifacts are permitted; never product releases.
        uploads = re.findall(r"(?m)^\s*name:\s*(\S+)\s*$", self.workflow)
        self.assertIn("Odin3-Sway-DSI-HDR-Lab", uploads)
        self.assertIn("Odin3-Aurora-DSI-HDR-Lab", uploads)
        self.assertNotIn("Aurora-Linux-aarch64", uploads)
        self.assertEqual(self.workflow.count("uses: actions/upload-artifact@v7"), 2)
        self.assertEqual(self.workflow.count("retention-days: 7"), 2)
        self.assertIn("needs: [isolated-hdr-compile]", self.workflow)
        self.assertIn("opt_in_default_off", self.workflow)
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
        self.assertIn('if (!test_only && ((state->committed & (OUTPUT_ODIN_ROTATION | OUTPUT_ODIN_DSI_HDR_LUT | OUTPUT_ODIN_NATIVE_LUT)) ||', self.patch)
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


    def test_private_branch_permissions_and_artifact_allowlist(self):
        branch = "exp/odin3-dsi-hdr-w135-5adb9759"
        guard = f"    if: github.event_name == 'push' && github.ref == 'refs/heads/{branch}'"
        self.assertEqual(self.workflow.count(guard), 3)
        self.assertEqual(self.workflow.count(f'test "$GITHUB_REF" = refs/heads/{branch}'), 3)
        self.assertEqual(self.workflow.count("persist-credentials: false"), 3)
        self.assertEqual(re.findall(r"(?m)^  ([\w-]+):$", self.workflow.split("\njobs:\n")[1]),
                         ["isolated-hdr-compile", "isolated-hdr-aurora", "linux-arm64-tests"])
        self.assertEqual(self.workflow.count("permissions:"), 1)
        self.assertNotRegex(self.workflow, r"(?im)actions/(?:download-artifact|create-release)|(?<!:):\s*write\b|\b(?:sudo\s+)?(?:reboot|shutdown|mount|modprobe|systemctl|swaymsg)\s")
        self.assertNotRegex(self.workflow, r"(?i)\b(?:ssh|scp|sftp|rsync|gh release|git push)\b|\.ssh/|--privileged")
        self.assertEqual(self.workflow.count("uses: actions/upload-artifact"), 2)
        for pkg in ("Odin3-Sway-DSI-HDR-Lab", "Odin3-Aurora-DSI-HDR-Lab"):
            upload = ("        uses: actions/upload-artifact@v7\n"
                      "        with:\n"
                      f"          name: {pkg}\n"
                      "          path: |\n"
                      f"            dist-hdr/{pkg}.tar.gz\n"
                      f"            dist-hdr/{pkg}.tar.gz.sha256\n"
                      "          retention-days: 7\n"
                      "          if-no-files-found: error\n")
            self.assertEqual(self.workflow.count(upload), 1)
        self.assertEqual(self.workflow.count('"run_id": int(os.environ["GITHUB_RUN_ID"])'), 2)
        self.assertEqual(self.workflow.count('"run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"])'), 2)
        self.assertEqual(self.workflow.count('"hardware_and_lab_status": "NOT_RUN"'), 2)
        self.assertEqual(self.workflow.count('sha256sum -c SHA256SUMS.txt'), 2)

    def test_w134_regressions_and_titleless_stack_inputs_are_inherited(self):
        ref = (ROOT / ".github/workflows/linux-arm64.yml").read_text(encoding="utf-8")
        original = ref.split("      - name: Check isolated presentation accounting", 1)[1]
        hdr = "session::odin_observer::hdr::"
        start = "core_filters=(launch::game_resolution:: w132_ "
        self.assertEqual(original.count(start), 1)
        self.assertNotIn(hdr, original)
        self.assertEqual(self.workflow.split("      - name: Check isolated presentation accounting", 1)[1],
                         original.replace(start, start + hdr + " ", 1))
        host = ref[ref.index("      - uses: actions/setup-node@v7", ref.index("  linux-arm64:\n")):]
        self.assertIn(host.split("      - name: Install native build dependencies", 1)[0], self.workflow)
        pinned = "5004e66cf6ece64ea6e85e4d43084d7ed613862f5811d7029a74280b57520e1f"
        stack = PATCH.parent / "sway-1.12-titleless-stack.patch"
        self.assertEqual(hashlib.sha256(stack.read_bytes().replace(b"\r\n", b"\n")).hexdigest(), pinned)
        seq = ['strict_patch "$sway" "$patches/sway-1.12-presentation.patch" --forward\n',
               f'echo "{pinned}  $stack_patch" | sha256sum -c -',
               'strict_patch "$sway" "$stack_patch" --forward --dry-run',
               'strict_patch "$sway" "$stack_patch" --forward\n',
               'strict_patch "$sway" "$native_patch" --forward --dry-run',
               'strict_patch "$sway" "$native_patch" --forward\n',
               'meson compile -C sway-build', 'cmp candidate.manifest reapplied.manifest',
               'meson install -C sway-build --no-rebuild',
               "grep -aFq 'AURORA_ODIN_SWAY_TITLELESS_STACKS'",
               "grep -aFq 'WLR_ODIN_DSI_HDR'", 'titleless-stack.txt',
               'uses: actions/upload-artifact@v7']
        pos = 0
        for item in seq:
            pos = self.workflow.index(item, pos) + len(item)
        self.assertEqual(self.workflow.count("option=AURORA_ODIN_SWAY_TITLELESS_STACKS=1"), 1)
        self.assertIn('echo "default=off"', self.workflow)

    def test_w134_menu_xml_exact_stack_provenance_and_reversal(self):
        pins = {"sway-1.12-odin-menu.patch": ("0d1bc20c5f50eedb858305d1b7f93a1c2ee8e54c033d97df07428f8a8834de33", "menu_patch"),
                "aurora-odin-menu-v1.xml": ("840b1c9abb207f75db23b08c390cd239179abb1d315b7ffce162bdb7a840778f", "menu_xml")}
        for name, (sha, var) in pins.items():
            self.assertEqual(hashlib.sha256((PATCH.parent / name).read_bytes()).hexdigest(), sha)
            self.assertIn(f'echo "{sha}  ${var}" | sha256sum -c -', self.workflow)
        # Each package must record the same complete source inventory.
        inventories = re.findall(r'for name in \(("wlroots-0\.20\.2-rotation\.patch".*?)\)\s*\n\s*}', self.workflow, re.S)
        self.assertEqual(len(inventories), 2)
        expected = {"wlroots-0.20.2-rotation.patch", "wlroots-0.20.2-dsi-hdr.patch",
                    "sway-1.12-text-input.patch", "sway-1.12-presentation.patch",
                    "sway-1.12-titleless-stack.patch", "odin-present.h", *pins,
                    "sway-1.12-odin-native-color.patch"}
        for inventory in inventories:
            names = re.findall(r'"([^"]+)"', inventory)
            self.assertCountEqual(names, expected)
        seq = [
            'strict_patch "$sway" "$stack_patch" --forward\n',
            'tree_manifest "$sway" > sway-w134-base.manifest',
            'strict_patch "$sway" "$menu_patch" --forward --dry-run',
            'strict_patch "$sway" "$menu_patch" --forward\n',
            'test ! -e "$menu_dest"', 'test ! -L "$menu_dest"',
            'cp -- "$menu_xml" "$menu_dest"', 'cmp "$menu_xml" "$menu_dest"',
            '\n          apply_menu\n', 'tree_manifest "$sway" > sway-menu.manifest',
            'strict_patch "$sway" "$native_patch" --forward --dry-run',
            'strict_patch "$sway" "$native_patch" --forward\n',
            'tree_manifest "$sway" > sway-native.manifest',
            'strict_patch "$sway" "$native_patch" --reverse --dry-run',
            'strict_patch "$sway" "$native_patch" --reverse\n',
            'cmp sway-menu.manifest sway-reversed-native.manifest',
            'cmp "$menu_xml" "$menu_dest"', 'rm -- "$menu_dest"',
            'strict_patch "$sway" "$menu_patch" --reverse --dry-run',
            'strict_patch "$sway" "$menu_patch" --reverse\n',
            'cmp sway-w134-base.manifest sway-reversed-menu.manifest',
            '\n          apply_menu\n', 'cmp sway-menu.manifest sway-reapplied-menu.manifest',
            'strict_patch "$sway" "$native_patch" --forward --dry-run',
            'strict_patch "$sway" "$native_patch" --forward\n',
            'cmp sway-native.manifest sway-reapplied-native.manifest',
            'meson setup sway-build', 'meson compile -C sway-build',
            "grep -aFq 'aurora_odin_menu_v1'", "grep -aFq 'WLR_ODIN_MENU_NAV'",
            "grep -aFq 'AURORA_SWAY_EXECUTABLE'",
        ]
        pos = 0
        for token in seq:
            pos = self.workflow.index(token, pos) + len(token)

    def test_private_wlroots_compiles_with_fixed_luts_from_unchanged_model_sources(self):
        seq = [
            'mkdir "$embed"', 'model="$repo/apps/desktop/src/odin_sway/color"',
            'for src in lut.rs native.rs', 'cp "$model/$src" "$embed/$src"',
            'cmp "$model/$src" "$embed/$src"', 'mod lut;',
            'lut::Tables::build(100., 650., lut::Method::Uniform).unwrap().bytes()',
            'lut::native::payload(lut::native::Source::parse(stem).unwrap())',
            'rustc --edition=2024 -O "$embed/main.rs" -o "$embed/generate-tables"',
            '"$embed/generate-tables" "$embed"', 'if len(data) != 82720 or observed != expected:',
            '(out / "odin_native_embedded.h").open("w"', 'static const unsigned char odin_native_luts[4][82720]',
            '-DWLR_ODIN_W135_LUTS=1 -I$embed" meson setup wlr-build',
            'meson compile -C wlr-build', 'meson compile -C sway-build',
            '"$stage/libwlroots-0.20.so" "$embed"','or raw not in elf:',
            '"embedded_lut_sha256": json.loads(', 'name: Odin3-Sway-DSI-HDR-Lab',
        ]
        pos = 0
        for token in seq:
            pos = self.workflow.index(token, pos) + len(token)
        expected = {
            "uniform": "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1",
            "pq2020-to-native": "775d1f2f49780f729fe8bd24985c120ae065d907b0f9bd0afe5b5cb885de9d4a",
            "srgb-to-native": "448ac8086ca9110fb4d32b288d98a83e15a9ae86daf671920ac6c8e1ec74e727",
            "g22-709-to-native": "be36f3559dec61e75ddef20e49060f85ae586124544f9d1aec6ec9bfc1563f4f",
        }
        block = self.workflow.split("          refs = (", 1)[1].split("rows, pins", 1)[0]
        self.assertEqual(re.findall(r'\("([^"]+)", "([0-9a-f]{64})"\)', block), list(expected.items()))
        self.assertIn('embed="$scratch/native-luts"', self.workflow)
        self.assertEqual(self.workflow.count("-DWLR_ODIN_W135_LUTS=1"), 1)
        self.assertNotRegex(self.workflow, r"(?im)^\s*export CFLAGS|/etc/")
        self.assertNotIn("cargo", self.workflow.split('embed="$scratch/native-luts"', 1)[1].split("meson setup wlr-build", 1)[0])

    def test_five_distinct_complete_lut_reference_pins(self):
        expected = {
            "uniform.lut": "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1",
            "candidate-650nit-pq.lut": "5d162d821a16ce5967765cf2c953ee3a9d00ef9a0c369149dea9db02a18ac42a",
            "pq2020-to-native.lut": "775d1f2f49780f729fe8bd24985c120ae065d907b0f9bd0afe5b5cb885de9d4a",
            "srgb-to-native.lut": "448ac8086ca9110fb4d32b288d98a83e15a9ae86daf671920ac6c8e1ec74e727",
            "g22-709-to-native.lut": "be36f3559dec61e75ddef20e49060f85ae586124544f9d1aec6ec9bfc1563f4f",
        }
        block = self.workflow.split("expected_tables = {", 1)[1].split("}", 1)[0]
        self.assertEqual(re.findall(r'"([^"]+)": "([0-9a-f]{64})"', block), list(expected.items()))
        self.assertEqual(len(set(expected.values())), 5)
        for name, sha in expected.items():
            if name != "candidate-650nit-pq.lut":
                self.assertIn(sha, self.patch)
        for token in ("for name in expected_tables:", "if len(data) != 82720:",
                      'for name, expected in expected_tables.items():', 'actual = tables[name]["sha256"]',
                      'if actual != expected:', 'prov["tables"] = tables'):
            self.assertIn(token, self.workflow)

    def test_lab_table_lanes_remain_distinct_and_gate_offline_exports(self):
        for item in ('python3 -I -B tools/odin3-color-test.py "$bin"',
                     'export("uniform", allow=True)', '("pq2020-to-native", "pq2020-to-native.lut")',
                     '("dsi650-pq", "candidate-650nit-pq.lut")',
                     '("srgb-to-native", "srgb-to-native.lut")',
                     '("g22-709-to-native", "g22-709-to-native.lut")',
                     'native=not native', 'if actual != expected:',
                     'export(name, peak="650", dual=True)',
                     'env["WLR_ODIN_DSI_HDR"] = env["WLR_ODIN_DSI_NATIVE_HDR"] = "1"',
                     'for mode in ("uniform", "neutral"):', 'if original != export(mode,',
                     '775d1f2f49780f729fe8bd24985c120ae065d907b0f9bd0afe5b5cb885de9d4a',
                     '448ac8086ca9110fb4d32b288d98a83e15a9ae86daf671920ac6c8e1ec74e727',
                     'be36f3559dec61e75ddef20e49060f85ae586124544f9d1aec6ec9bfc1563f4f',
                     '"WLR_ODIN_DSI_NATIVE_HDR" if native else "WLR_ODIN_DSI_HDR"',
                     'export(name, enable=gate, peak=nits, native=native)', 'enable="1", peak="650", allow=True',
                     'res.returncode <= 0 or res.stdout', 'len(res.stdout) != 82720',
                     'report["dsi650_reference"](raw, pin)', 'data[:4112]', 'data[4112:]',
                     'Table identities overlap', 'libexec/host.js libexec/bridge.py'):
            self.assertIn(item, self.workflow)
        self.assertNotRegex(self.workflow, r"(?m)^\s*(?:export\s+)?(?:ARMADA_HDR_NITS|WLR_ODIN_DSI_HDR|WLR_ODIN_DSI_NATIVE_HDR)=")

if __name__ == "__main__":
    unittest.main()
