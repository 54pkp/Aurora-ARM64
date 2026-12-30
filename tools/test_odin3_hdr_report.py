"""Offline HDR and scanout evidence. No compositor, device or account needed."""

import hashlib
import io
import struct
import tempfile
import json
import runpy
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/odin3-hdr-report.py"
REPORT = runpy.run_path(str(SCRIPT))
PANEL = ROOT / "docs/odin3-internal-panel.json"
BT2020 = [708000, 292000, 170000, 797000, 131000, 46000, 312700, 329000]
PQ = {"blob_id": 19, "type": 0, "descriptor": 0, "eotf": 2}


def probe():
    return {
        "schema": "odin3-hdr-probe-v1", "complete": True,
        "manager_version": 2, "bound_version": 2, "features": [1, 5],
        "intents": [0], "transfer_functions": [2, 11], "primaries": [1, 6],
        "outputs": [{
            "name": "DP-1", "status": "ready", "icc": False,
            "tf_named": 11, "primaries_named": 6, "primaries_xy": BT2020,
            "min_lum_x10000": 50, "max_lum": 10000, "reference_lum": 203,
            "target_primaries_xy": BT2020, "target_min_lum_x10000": 50,
            "target_max_lum": 10000,
        }],
    }


def observations():
    path = ROOT / "packaging/odin3/experiments/hdr/plane-fixture.json"
    return json.loads(path.read_bytes())


def cli(payload, *args):
    return subprocess.run(
        [sys.executable, "-B", SCRIPT, *args], input=payload,
        capture_output=True, timeout=5, check=False,
    )


class Inventory(unittest.TestCase):
    def test_disconnected_outputs_do_not_reuse_a_stale_hdr_description(self):
        row = {"name": "DSI-1", "active": True, "features": {"hdr": True}, "hdr": True}
        for value in (None, False, True):
            result = REPORT["sway"]([dict(row, power=value)])[0]
            self.assertTrue(result["features"]["hdr"])
            self.assertIs(result["hdr"], True if value is True else None)
        self.assertIsNone(REPORT["sway"]([dict(row, active=False, power=True)])[0]["hdr"])
        old = REPORT["sway"]([dict(row, features=None)])[0]
        self.assertIsNone(old["features"]["hdr"])
        self.assertIs(old["hdr"], True)
        for key, value in (("power", "off"), ("active", 1), ("features", [])):
            with self.subTest(key=key), self.assertRaises(ValueError):
                REPORT["sway"]([{**row, key: value}])

    def test_blob_type_is_unambiguous_even_with_atomic_and_immutable_flags(self):
        key = "HDR_OUTPUT_METADATA"
        for bits in range(256):
            for atomic in (0, 1 << 31):
                props = [{"name": key, "flags": bits | atomic}]
                self.assertIs(REPORT["blob_property"](props, key), bits in (16, 20))

    def test_sway_missing_applied_disabled_and_filtered(self):
        result = REPORT["sway"]([
            {"name": "DSI-1", "active": True, "features": {"hdr": True}, "hdr": False,
             "serial": "private", "current_workspace": "private"},
            {"name": "DP-2", "active": False},
            {"name": "private", "hdr": True, "active": True},
        ])
        self.assertTrue(result[0]["features"]["hdr"])
        self.assertFalse(result[0]["hdr"])
        self.assertIsNone(result[1]["features"]["hdr"])
        self.assertIsNone(result[1]["hdr"])
        self.assertTrue(result[2]["hdr"])
        self.assertNotIn("private", json.dumps(result))
        with self.assertRaises(ValueError):
            REPORT["sway"]([{"name": "DSI-1", "hdr": 1}])

    def test_probe_mixed_outputs_keep_input_capabilities_separate(self):
        data = probe()
        data["outputs"] += [
            dict(data["outputs"][0], name="DSI-1", tf_named=2, primaries_named=None),
            {"name": "DP-2", "status": "failed", "failure_cause": 0, "icc": False},
            {"name": None, "status": "ready", "icc": True},
        ]
        view = REPORT["probe"](data)
        self.assertTrue(view["pq"] and view["bt2020"])
        self.assertEqual([row["encoding"] for row in view["outputs"]],
                         ["pq-bt2020", "gamma22", "unknown", "icc"])
        self.assertEqual(view["outputs"][2]["failure_cause"], 0)

    def test_known_curves_do_not_inherit_manager_pq(self):
        for tf, name in ((1, "bt1886"), (5, "ext-linear"), (13, "hlg"),
                         (14, "compound-power-2-4")):
            data = probe()
            data["outputs"][0]["tf_named"] = tf
            view = REPORT["probe"](data)
            self.assertTrue(view["pq"])
            self.assertEqual(view["outputs"][0]["encoding"], name)

    def test_probe_no_protocol(self):
        data = dict(probe(), manager_version=0, bound_version=0, features=[],
                    intents=[], transfer_functions=[], primaries=[],
                    outputs=[{"name": "DSI-1", "status": "unavailable", "icc": False}])
        self.assertFalse(REPORT["probe"](data)["pq"])

    def test_probe_rejects_incomplete_and_conflicting_records(self):
        for changes in (
            {"primaries_xy": [0] * 8}, {"target_max_lum": None},
            {"tf_named": None}, {"tf_power_x10000": 22000},
            {"max_lum": 2}, {"icc": 0}, {"status": "failed", "failure_cause": 1},
        ):
            data = probe()
            data["outputs"][0].update(changes)
            with self.subTest(changes=changes), self.assertRaises((TypeError, ValueError)):
                REPORT["probe"](data)
        for changes in (
            {"complete": False}, {"manager_version": 0}, {"bound_version": 3},
            {"features": [1, 1]}, {"outputs": probe()["outputs"] * 2},
            {"intents": [2]}, {"features": [1, 6]},
            {"bound_version": 1, "transfer_functions": [2, 14]},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                REPORT["probe"](dict(probe(), **changes))

    def test_property_inventory_never_reports_active_hdr(self):
        caps = {
            "complete": True, "connector": 36, "panel_crtc": 257,
            "plane_color_api": True, "planes": [{"id": 47}],
            "connector_props": [{"name": "HDR_OUTPUT_METADATA", "flags": 16}],
            "crtc_props": [{"name": "DPU_3D_LUT", "flags": 16}],
        }
        self.assertEqual(REPORT["caps"](caps), {
            "hdr_metadata_property": True, "crtc_lut": True, "plane_color_api": True,
        })
        caps["connector_props"].clear()
        self.assertFalse(REPORT["caps"](caps)["hdr_metadata_property"])
        for changes in ({"complete": False}, {"planes": [{"id": 1}] * 2}):
            with self.assertRaises(ValueError):
                REPORT["caps"](dict(caps, **changes))

    def test_historical_panel_and_current_probe_do_not_prove_coexistence(self):
        run = cli(json.dumps(probe()).encode(), "--panel", PANEL, "--probe", "-")
        self.assertEqual(run.returncode, 0, run.stderr)
        data = json.loads(run.stdout)
        self.assertEqual(data["panel"], {
            "completed_runs": 11, "failed_runs": 1, "primary_runs": 6,
            "flip_aligned_runs": 4, "ten_bit_client_runs": 10,
            "ten_bit_primary_runs": 5, "menu_zero": 0,
        })
        self.assertNotIn("observations", data)
        self.assertEqual(data["visual_effect"], "unverified")
        self.assertEqual(data["frame_generation"], "unverified")

    def test_historical_conflicting_flip_alignment_rejected(self):
        data = json.loads(PANEL.read_bytes())
        phase = next(r["phases"]["full"] for r in data["runs"]
                     if r.get("variant") == "on")
        phase["flips"]["duplicate"] = 1
        with self.assertRaises(ValueError):
            REPORT["panel"](data)


class SameFlip(unittest.TestCase):
    def test_consistent_native_gamma_plane_does_not_require_hdr10(self):
        view = REPORT["observations"](observations())
        self.assertEqual(view, {
            "scope": "fixture", "frames": 3, "scanout": "primary-aligned",
            "table": "neutral", "auto_hdr": "plane-lut-consistent",
            "hdr10_metadata": "unknown", "coexistence": "indicators-aligned",
        })

    def test_ten_bit_direct_without_color(self):
        data = observations()
        for frame in data["frames"]:
            del frame["color"]
            frame["planes"][0]["fourcc"] = "XR30"
        view = REPORT["observations"](data)
        self.assertEqual(view["scanout"], "primary-aligned")
        for key in ("auto_hdr", "coexistence"):
            self.assertEqual(view[key], "unverified")
        self.assertEqual(view["hdr10_metadata"], "unknown")

    def test_pre_rotated_and_uniform_table(self):
        data = dict(observations(), wl_transform=1, buffer=[1080, 1920])
        for frame in data["frames"]:
            frame["flip"][5] = frame["color"]["flip"][5] = 0
            frame["planes"][0].update(
                rotation_mask=1, buffer=data["buffer"], source_xywh=[0, 0, 1080, 1920]
            )
            frame["color"]["lut_sha256"] = (
                "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1"
            )
        view = REPORT["observations"](data)
        self.assertEqual(view["table"], "uniform")
        self.assertEqual(view["coexistence"], "indicators-aligned")

    def test_static_metadata_and_double_transform(self):
        for blob, expected in (
            (PQ, "pq-static"), (dict(PQ, eotf=3), "other"),
            (dict(PQ, descriptor=1), "other"), ({"blob_id": 0}, "unset"),
        ):
            data = dict(observations(), source="hdr10")
            for frame in data["frames"]:
                frame["color"]["metadata"] = blob
            view = REPORT["observations"](data)
            self.assertEqual(view["hdr10_metadata"], expected)
            self.assertEqual(view["auto_hdr"], "possible-double-mapping")
            self.assertEqual(view["coexistence"], "unverified")

    def test_mixed_signal_cannot_hide_pq(self):
        for other in (None, {"blob_id": 0}, dict(PQ, eotf=3)):
            data = observations()
            data["frames"][0]["color"]["metadata"] = PQ
            data["frames"][1]["color"]["metadata"] = other
            view = REPORT["observations"](data)
            self.assertEqual(view["hdr10_metadata"], "mixed")
            self.assertEqual(view["auto_hdr"], "unverified")
            self.assertEqual(view["coexistence"], "unverified")

    def test_color_cannot_be_transferred_between_flips(self):
        for i in range(6):
            data = observations()
            key = data["frames"][1]["color"]["flip"]
            key[i] = 0 if i == 5 else key[i] + (1000 if i == 1 else 1)
            view = REPORT["observations"](data)
            self.assertEqual(view["scanout"], "primary-aligned")
            self.assertEqual(view["coexistence"], "unverified")

    def test_bypassed_unknown_or_changed_pipeline(self):
        for changes in (
            {"bypass": [True, False]}, {"bypass": [False, 0]}, {"pipeline": 0},
            {"lut_sha256": "a" * 64}, {"pipeline": 72}, {"lut_sha256": None},
        ):
            data = observations()
            data["frames"][1]["color"].update(changes)
            with self.subTest(changes=changes):
                self.assertEqual(REPORT["observations"](data)["auto_hdr"], "unverified")

    def test_geometry_rotation_and_snapshot_identity(self):
        for changes in (
            {"rotation_mask": 2}, {"origin": [2, 2]}, {"crtc": 258}, {"stable": False},
            {"fb": 301}, {"modifier": None}, {"fourcc": "????"},
            {"source_xywh": [0, 0, 1080, 1920]}, {"t_ns": 2_000_000_000},
        ):
            data = observations()
            data["frames"][1]["planes"][0].update(changes)
            with self.subTest(changes=changes):
                self.assertEqual(REPORT["observations"](data)["scanout"], "unverified")

    def test_overlay_or_second_primary(self):
        for role in ("overlay", "primary"):
            data = observations()
            rows = data["frames"][1]["planes"]
            rows.append(dict(rows[0], plane=68, type=role))
            self.assertEqual(REPORT["observations"](data)["coexistence"], "unverified")

    def test_frame_clock_and_sequence_are_consistent(self):
        for seq, at in (
            (10, 1_008_333_000),  # duplicate sequence
            (11, 1_000_000_000),  # duplicate time
            (11, 1_001_000_000),  # interval cannot represent one refresh
            (14, 1_008_333_000),  # one interval, four sequences
        ):
            data = observations()
            frame = data["frames"][1]
            for key in (frame["flip"], frame["feedback"], frame["color"]["flip"]):
                key[:2] = [seq, at]
            frame["planes"][0]["t_ns"] = at + 1000
            self.assertEqual(REPORT["observations"](data)["coexistence"], "unverified")
        data = observations()
        # Inside the nominal period but already at the next observed flip.
        data["frames"][0]["planes"][0]["t_ns"] = 1_008_333_000
        self.assertEqual(REPORT["observations"](data)["coexistence"], "unverified")

    def test_missing_or_weak_scanout_signals(self):
        for changes in (
            {"direct": None}, {"direct": False},
            {"feedback": [10, 1_000_000_000, 7]},
            {"feedback": [10, 1_000_000_000, 8]},
            {"feedback": [11, 1_000_000_000, 15]},
        ):
            data = observations()
            data["frames"][0].update(changes)
            self.assertEqual(REPORT["observations"](data)["scanout"], "unverified")
        data = observations()
        data["frames"].pop()
        self.assertEqual(REPORT["observations"](data)["scanout"], "unverified")

    def test_native_or_composed_input_does_not_inherit_lut_result(self):
        for changes in ({"source": "unknown"}, {"path": "compositor"}, {"path": "off"}):
            data = dict(observations(), **changes)
            self.assertEqual(REPORT["observations"](data)["coexistence"], "unverified")
        for changes in ({"scope": "virtual"}, {"output": "DP-1"}):
            with self.assertRaises(ValueError):
                REPORT["observations"](dict(observations(), **changes))


class MetadataBytes(unittest.TestCase):
    # Little-endian hdr_output_metadata with nonzero tail padding.
    RAW = bytes.fromhex(
        "00000000 02 00 0100 0200 0300 0400 0500 0600 0700 0800 "
        "6400 0800 e803 9001 abcd"
    )

    def test_standalone_blob_is_unbound_even_with_physical_history(self):
        run = cli(self.RAW, "--hdr-blob", "-", "--panel", PANEL)
        self.assertEqual(run.returncode, 0)
        result = json.loads(run.stdout)
        self.assertNotIn("observations", result)
        self.assertEqual(result["hdr_blob"], {
            "binding": "unknown", "signal": "pq-static", "type": 0,
            "eotf": 2, "descriptor": 0, "primaries_xy_x50000": [1, 2, 3, 4, 5, 6],
            "white_xy_x50000": [7, 8], "mastering_max": 100,
            "mastering_min_x10000": 8, "max_cll": 1000, "max_fall": 400,
        })

    def test_lengths_and_non_pq(self):
        for raw in (b"", self.RAW[:-1], self.RAW + b"x"):
            run = cli(raw, "--hdr-blob", "-")
            self.assertEqual(run.returncode, 2)
            self.assertFalse(run.stdout)
        for offset in (0, 4, 5):
            raw = bytearray(self.RAW)
            raw[offset] = 3
            self.assertEqual(REPORT["standalone_blob"](raw)["signal"], "other")

    def test_bound_blob_rejects_contradictions_and_stale_identity(self):
        data = observations()
        for frame in data["frames"]:
            frame["color"]["metadata"] = {"blob_id": 20, "raw_hex": self.RAW.hex()}
        result = REPORT["observations"](data)
        self.assertEqual(result["hdr10_metadata"], "pq-static")
        self.assertEqual(result["coexistence"], "unverified")
        self.assertIn("conflicting-signal", result["issues"])
        metadata = data["frames"][0]["color"]["metadata"]
        for changes in ({"blob_id": 0}, {"raw_hex": "00"}, {"eotf": 3}, {"type": False}):
            with self.assertRaises(ValueError):
                REPORT["metadata"](dict(metadata, **changes))
        data["frames"][0]["color"]["flip"][4] += 1
        result = REPORT["observations"](data)
        self.assertIn("color-flip-mismatch", result["issues"])
        self.assertNotEqual(result["hdr10_metadata"], "pq-static")

    def test_diagnostics_are_independent_of_input_strings(self):
        data = observations()
        data["frames"][0]["planes"][0]["modifier"] = "private"
        data["frames"][1]["feedback"][2] = 8
        del data["frames"][2]["color"]
        result = REPORT["observations"](data)
        self.assertEqual(result["issues"], [
            "missing-color", "missing-presentation-flags", "plane-changed",
            "unknown-format-or-modifier",
        ])
        self.assertNotIn("private", json.dumps(result))


class Dsi650Pq(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Deliberately synthetic: shape is not product provenance.
        words = struct.Struct("<4I")
        shaper = [words.pack(v, v, v, 0) for v in
                  [((i * 65535 + 128) // 256) * 65537 for i in range(257)]]
        values = [(i * 46200 // 16) * 65537 for i in range(17)]
        cube = [words.pack(r, g, b, 0) for b in values for g in values for r in values]
        cls.raw = b"".join(shaper + cube)
        cls.pin = hashlib.sha256(cls.raw).hexdigest()
        cls.parts = REPORT["dsi650_reference"](cls.raw, cls.pin)

    def record(self):
        data = dict(observations(), schema=REPORT["DSI650_SCHEMA"], source="sdr-gamma22-bt709")
        for frame in data["frames"]:
            frame["color"] = {
                "flip": frame["flip"][:], "t_ns": frame["planes"][0]["t_ns"], "pipeline": 71,
                "signal": {"connector": 36, "crtc": 257, "colorspace": "BT2020_RGB",
                           "source_explicit": True, "source_tf": 2, "source_primaries": 1,
                           "output_tf": 11, "output_primaries": 6},
                "metadata": {"blob_id": 19, "raw_hex": MetadataBytes.RAW.hex()},
                "ops": [
                    dict(id=71, type=1, size=257, next=72, interp=0, bypass=False,
                         data_blob_id=21, data_bytes=4112, data_sha256=self.parts[0]),
                    dict(id=72, type=4, size=17, next=0, interp=0, bypass=False,
                         data_blob_id=22, data_bytes=78608, data_sha256=self.parts[1]),
                ],
            }
        return data

    def review(self, data):
        return REPORT["dsi650_pq"](data, self.parts, self.pin)

    def test_distinct_pq_path_and_legacy_native_gamma_unchanged(self):
        out = self.review(self.record())
        self.assertEqual(out["scope"], "fixture")
        self.assertEqual(out["scanout"], "primary-aligned")
        self.assertEqual(out["pq_binding"], "same-flip-indicators-aligned")
        self.assertEqual(out["device_acceptance"], "not_verified")
        self.assertNotIn("auto_hdr", out)
        self.assertEqual(REPORT["observations"](observations())["auto_hdr"], "plane-lut-consistent")
        with self.assertRaises(ValueError):
            REPORT["observations"](self.record())

    def test_ref_rejects_wrong_pin_truncation_and_native_white_scaling(self):
        bad = bytearray(self.raw)
        struct.pack_into("<4I", bad, len(bad) - 16, 0xffffffff, 0xffffffff, 0xffffffff, 0)
        for raw, pin in ((self.raw, "0" * 64), (self.raw[:-1], self.pin),
                         (bad, hashlib.sha256(bad).hexdigest())):
            with self.assertRaises(ValueError):
                REPORT["dsi650_reference"](raw, pin)

    def test_scope_source_formats_and_direct_are_required(self):
        for change in ({"path": "compositor"}, {"hz": 60}, {"source": "hdr10"},
                       {"source": "sdr-gamma22-native"}):
            self.assertEqual(self.review(dict(self.record(), **change))["pq_binding"], "unverified")
        data = self.record()
        data["frames"][1]["planes"][0]["fourcc"] = "XR30"
        self.assertEqual(self.review(data)["pq_binding"], "unverified")
        data = self.record()
        data["frames"][0]["direct"] = False
        self.assertEqual(self.review(data)["pq_binding"], "unverified")

    def test_signal_needs_current_explicit_sdr_and_same_connector_state(self):
        for changes in ({"colorspace": "Default"}, {"source_tf": 11}, {"source_primaries": 6},
                        {"source_explicit": 1}, {"crtc": 258}, {"output_tf": 2},
                        {"output_primaries": 1}, {"connector": 37}):
            with self.subTest(changes=changes):
                data = self.record()
                data["frames"][1]["color"]["signal"].update(changes)
                self.assertEqual(self.review(data)["pq_binding"], "unverified")

    def test_missing_wrong_or_unbound_raw_metadata(self):
        raw = bytearray(MetadataBytes.RAW)
        raw[4] = 3
        for blob in (None, PQ, {"blob_id": 0, "raw_hex": MetadataBytes.RAW.hex()},
                     {"blob_id": 19, "raw_hex": raw.hex()},
                     {"blob_id": 20, "raw_hex": MetadataBytes.RAW.hex()}):
            data = self.record()
            data["frames"][1]["color"]["metadata"] = blob
            self.assertEqual(self.review(data)["pq_binding"], "unverified")

    def test_exact_flip_and_shared_snapshot_required(self):
        for position in range(6):
            data = self.record()
            data["frames"][1]["color"]["flip"][position] += (1000 if position == 1 else 1)
            self.assertEqual(self.review(data)["pq_binding"], "unverified")
        data = self.record()
        data["frames"][0]["color"]["t_ns"] += 1000
        self.assertEqual(self.review(data)["pq_binding"], "unverified")
        data["frames"][0]["color"]["t_ns"] = data["frames"][1]["flip"][1]
        self.assertEqual(self.review(data)["pq_binding"], "unverified")

    def test_two_active_linked_reference_data_blobs_required(self):
        for changed in ({"next": 71}, {"data_blob_id": 21}, {"data_bytes": 4112},
                        {"data_sha256": self.parts[0]}, {"bypass": 0}, {"bypass": True},
                        {"type": 1}, {"size": 257}, {"interp": 1}, {"id": 73}):
            data = self.record()
            data["frames"][1]["color"]["ops"][1].update(changed)
            self.assertEqual(self.review(data)["pq_binding"], "unverified")
        data = self.record()
        data["frames"][1]["color"]["pipeline"] = 72
        self.assertEqual(self.review(data)["pq_binding"], "unverified")

    def test_cli_requires_independently_pinned_saved_artifact(self):
        payload = json.dumps(self.record()).encode()
        args = ["--dsi650-pq", "-"]
        self.assertEqual(cli(payload, *args).returncode, 2)
        with tempfile.TemporaryDirectory(dir=ROOT) as d:
            path = Path(d) / "candidate.lut"
            path.write_bytes(self.raw)
            args += ["--candidate-lut", path, "--candidate-lut-sha256"]
            run = cli(payload, *args, self.pin)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(json.loads(run.stdout)["dsi650_pq"]["scope"], "fixture")
            self.assertNotIn("observations", json.loads(run.stdout))
            bad = cli(payload, *args, "e" * 64)
            self.assertEqual(bad.returncode, 2)
            self.assertFalse(bad.stdout)


class AppliedDsiPatch(unittest.TestCase):
    """Apply the real isolated sources in memory: no DRM, output, or filesystem writes."""

    root = ROOT / "packaging/odin3/experiments"

    def layer(self, files, filename, read):
        import re
        lines = (self.root / filename).read_text(encoding="utf8").splitlines(keepends=True)
        i = 0
        while i < len(lines):
            if not lines[i].startswith("--- "):
                i += 1
                continue
            old = lines[i][4:].strip()
            path = lines[i + 1][4:].strip().removeprefix("b/")
            i += 2
            if path not in files:
                files[path] = [] if old == "/dev/null" else read(path).splitlines(keepends=True)
            src, out, pos = files[path], [], 0
            while i < len(lines) and lines[i].startswith("@@ "):
                h = re.match(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", lines[i])
                self.assertIsNotNone(h, (filename, path))
                a, n, b, m = (int(h[1]), int(h[2] or 1), int(h[3]), int(h[4] or 1))
                start, dest = a - bool(n), b - bool(m)
                i += 1
                remove, add = [], []
                while len(remove) < n or len(add) < m:
                    l = lines[i]
                    self.assertIn(l[0], " +-")
                    i += 1
                    if l[0] != "+":
                        remove.append(l[1:])
                    if l[0] != "-":
                        add.append(l[1:])
                self.assertGreaterEqual(start, pos)
                self.assertEqual(src[start:start+n], remove, (filename, path, a))
                out.extend(src[pos:start])
                self.assertEqual(len(out), dest, (filename, path, b))
                out.extend(add)
                pos = start + n
            files[path] = out + src[pos:]

    def test_pinned_wlroots_successful_buffer_completion_is_only_publisher(self):
        import tarfile
        archive = self.root / "vendor/wlroots-0.20.2.tar.gz"
        self.assertEqual(hashlib.sha256(archive.read_bytes()).hexdigest(),
                         "972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343")
        with tarfile.open(archive) as tar:
            read = lambda p: tar.extractfile("wlroots-0.20.2/" + p).read().decode("utf8")
            fs = {}
            self.layer(fs, "wlroots-0.20.2-rotation.patch", read)
            self.assertNotIn("odin_dsi_mapping", "".join(fs["backend/drm/drm.c"]))
            self.layer(fs, "wlroots-0.20.2-dsi-hdr.patch", read)
        drm = "".join(fs["backend/drm/drm.c"])
        submit = drm.split("static void odin_dsi_record_submit", 1)[1].split("static enum", 1)[0]
        complete = drm.split("static enum wlr_odin_dsi_mapping odin_dsi_completed_map", 1)[1].split("static void", 1)[0]
        for identity in ("flip->connectors_len != 1", 'strcmp(c->name, "DSI-1")', "WLR_OUTPUT_STATE_BUFFER",
                         "state->primary_fb->id", "state->hdr_output_metadata", "state->base->odin_dsi_auto_source"):
            self.assertIn(identity, submit)
        for guard in ("!current", "!presented", "fd != c->backend->fd", "!c->backend->session->active",
                      "c->id != s->connector", "c->output.commit_seq != s->seq", "p->id != s->plane",
                      "p->current_fb->id != s->fb", "c->hdr_output_metadata != s->metadata",
                      "p->odin_native_verified_kind == kind", "!c->backend->odin_native_failed"):
            self.assertIn(guard, complete)
        self.assertNotIn("drmMode", submit + complete)
        self.assertEqual(drm.count("odin_dsi_record_submit(state, page_flip);"), 1)
        self.assertIn("if (ok && !test_only)", drm)
        event = drm[drm.index("present_event.odin_native_transition ="):]
        self.assertLess(event.index("drm_odin_native_complete("), event.index("present_event.odin_dsi_mapping ="))
        scene = "".join(fs["types/scene/wlr_scene.c"])
        self.assertIn("data->odin_scanout_source == ODIN_NATIVE_G22_709 &&", scene)
        self.assertIn("data->odin_native_flag == OUTPUT_ODIN_NATIVE_UNIFORM || "
                      "data->odin_native_flag == OUTPUT_ODIN_NATIVE_G22_SOFT", scene)
        # A submitted token alone is not applied evidence; it takes the
        # validated source, a successful real flip, and actual table identity.
        self.assertIn("pending.odin_dsi_auto_source ? data->odin_dsi_tuning_request : 0", scene)
        self.assertIn("state->base->odin_dsi_auto_source && state->base->odin_dsi_tuning_request", submit)
        self.assertIn("present_event.odin_dsi_tuning_request = native.dsi.tuning_request", event)
        self.assertLess(event.index("present_event.odin_dsi_mapping ="), event.index("present_event.odin_dsi_tuning_request ="))
        native = "".join(fs["backend/drm/odin_dsi_native.h"])
        self.assertIn("odin_native_tables(lut, ODIN_ENTRIES, original)", native)
        self.assertIn("if (kind == ODIN_NATIVE_G22_SOFT) return false;", native)
        self.assertLess(native.index("if (kind == ODIN_NATIVE_G22_SOFT) return false;"),
                        native.index("int fd=odin_native_open(kind);"))
        self.assertIn("odin_native_readback_tables(drm->fd, data, e->kind, hash)", native)
        policy = "".join(fs["backend/drm/odin_native_policy.h"])
        self.assertIn("odin_native_tables(lut, count, ODIN_NATIVE_UNIFORM)", policy)
        self.assertIn("odin_native_tables(lut, count, ODIN_NATIVE_G22_SOFT)", policy)
        state = "".join(fs["types/output/state.c"])
        self.assertIn("state->odin_dsi_auto_source = false", state)
        self.assertIn("copy.odin_dsi_auto_source = src->odin_dsi_auto_source", state)

    def test_pinned_sway_old_flip_and_additive_native_epoch(self):
        import os
        import tarfile
        src = os.environ.get("AURORA_QA_SWAY_SOURCE_DIR")
        archive = os.environ.get("AURORA_QA_SWAY_ARCHIVE")
        if not src and not archive:
            self.skipTest("set an already-local pinned Sway source directory or archive")
        manifest = {}
        def exercise(raw):
            def read(name):
                data = raw(name).replace(b"\r\n", b"\n")
                manifest[name] = hashlib.sha256(data).hexdigest()
                return data.decode("utf8")
            fs = {}
            for suffix in ("text-input", "presentation", "titleless-stack", "odin-menu"):
                self.layer(fs, "sway-1.12-" + suffix + ".patch", read)
            old = "".join(fs["sway/ipc-json.c"])
            self.assertIn('"aurora_drm_output_flip"', old)
            self.assertNotIn('"dsi_color"', old)
            self.layer(fs, "sway-1.12-odin-native-color.patch", read)
            native = "".join(fs["sway/ipc-json.c"])
            for key in ('"native-pq"', '"standard-pq"', '"auto"', '"output_id"', '"activation"', '"dsi_color"'):
                self.assertIn(key, native)
            self.assertIn("flip.seq != output->wlr_output->commit_seq", native)
            self.assertIn("ns > output->odin_map_epoch", native)
            self.assertIn('"aurora_drm_output_flip", sample', native)
            out = "".join(fs["sway/desktop/output.c"])
            ipc = "".join(fs["sway/ipc-server.c"])
            readback = ipc.split("void ipc_odin_profile_present", 1)[1].split("static bool odin_profile_reply", 1)[0]
            for key in ("out != odin_profile_target()", "e->odin_dsi_tuning_request != odin_profile.revision",
                        "!e->odin_dsi_tuning_v1", "odin_profile_expired()"):
                self.assertIn(key, readback)
            profile = ipc.split("static bool odin_profile_reply", 1)[1].split("static void odin_tear_count_views", 1)[0]
            for key in ("peer.pid == odin_color.owner", "peer.uid == geteuid()", "out->odin_tuning_v1",
                        "v[1] == odin_profile.output", "v[2] == odin_profile.activation",
                        "v[3] == odin_profile.binding", "v[4] == odin_profile.revision", "v[5] >= 1 && v[5] <= 2"):
                self.assertIn(key, profile)
            self.assertNotIn("ipc_get_output", profile)
            self.assertIn("ipc_odin_profile_failed(output, opts.odin_dsi_tuning_request)", out)
            for key in ("server->session->events.active", "server->session->events.destroy",
                        "output->odin_map = WLR_ODIN_DSI_UNKNOWN", "wlr_output->events.commit",
                        "WLR_OUTPUT_PRESENT_HW_CLOCK | WLR_OUTPUT_PRESENT_HW_COMPLETION"):
                self.assertIn(key, out)
        if archive:
            archive = Path(archive)
            self.assertEqual(hashlib.sha256(archive.read_bytes()).hexdigest(),
                             "ce99acaba09282e565313699636f767a62c4d6aa772c036b3dd26762be8e0676")
            with tarfile.open(archive) as tar:
                exercise(lambda p: tar.extractfile("sway-88869399f421d9180dd8b6ed0b5a1f4a3585d252/" + p).read())
        else:
            exercise(lambda p: (Path(src) / p).read_bytes())
        # Pins the exact 24 original (not generated or patched) files consumed.
        identity = "".join(n + " " + manifest[n] + "\n" for n in sorted(manifest)).encode()
        self.assertEqual(hashlib.sha256(identity).hexdigest(),
                         "79419770a0f3ff753a7b0e4bf2028f6a5bf265ae70e2bea441baa1d71a363335")


class ManagedG22Tables(unittest.TestCase):
    """Independent closed-form model of the two permitted table identities."""

    def test_exact_stock_and_soft_from_stock_shaper_and_rgb_cube(self):
        import math
        def word(x):
            return math.floor(max(0., min(1., x)) * 65535. + .5) * 65537
        def stock_peak(x):
            if x in (0., 1.):
                return x
            white, peak = (32. * (n / 10000.) ** (1. / 2.4) for n in (100., 650.))
            c = math.log1p(white * (x ** 2.2) ** (1. / 2.4)) / math.log1p(white)
            if c <= 1.077 * .7399:
                k = c / 1.077
            elif c >= .5 * (1. + .9909):
                k = 2. * c - 1.
            else:
                d = 2.7811 ** 2 - 4. * 1.151 * (.6302 + c)
                k = min(.9909, max(.7399, 2. * (.6302 + c) / (2.7811 + math.sqrt(d))))
            return (math.expm1(k * math.log1p(peak)) / peak) ** (2.4 / 2.2)
        def soft(pixel):
            linear = [(v / 4294967295.) ** 2.2 for v in pixel]
            peak = max(linear)
            if not peak:
                return (0, 0, 0)
            gain = 2. ** -.5
            top = (peak * gain) / (1. + (gain - 1.) * peak)
            if linear[0] == linear[1] == linear[2]:
                return (word(top ** (1. / 2.2)),) * 3
            r, g, b = [v / peak * top for v in linear]
            y = .22897456406974875*r + .6917385218365064*g + .079286914093745*b
            delta = [v - y for v in (r, g, b)]
            wall = max(v / (1. - y) if v > 0. else -v / y if v < 0. else 0. for v in delta)
            width, knee = .175, 1. - .175
            d = wall - knee
            scale = 1. if wall <= knee else (knee + width*d/(width+d))/wall
            return tuple(word(max(0., min(1., y+scale*v)) ** (1. / 2.2)) for v in delta)
        shaper = b"".join(struct.pack("<4I", *([word(i/256.)]*3), 0) for i in range(257))
        base, tuned = bytearray(shaper), bytearray(shaper)
        greys = []
        for b in range(17):
            for g in range(17):
                for r in range(17):
                    m = max(r, g, b)
                    rgb = tuple(word(v / m * stock_peak(m/16.)) for v in (r, g, b)) if m else (0, 0, 0)
                    base.extend(struct.pack("<4I", *rgb, 0))
                    val = soft(rgb)
                    tuned.extend(struct.pack("<4I", *val, 0))
                    if r == g == b:
                        self.assertEqual(val, (val[0],) * 3)
                        greys.append(val[0])
        self.assertEqual(len(base), 82720)
        self.assertEqual(len(tuned), len(base))
        self.assertEqual(base[:4112], tuned[:4112])
        self.assertEqual(greys, sorted(greys))
        self.assertEqual((greys[0], greys[-1]), (0, 4294967295))
        digests = tuple(hashlib.sha256(blob).hexdigest() for blob in (base, tuned))
        self.assertEqual(digests, (
            "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1",
            "9896fc19819afeffce55660b6ae3b11d9ac3b2638752d9b75f3d677d42b4b619",
        ))
        patch = (AppliedDsiPatch.root / "wlroots-0.20.2-dsi-hdr.patch").read_text(encoding="utf8")
        self.assertIn('case ODIN_NATIVE_UNIFORM: return "' + digests[0] + '";', patch)
        self.assertIn('case ODIN_NATIVE_G22_SOFT: return "' + digests[1] + '";', patch)


class InputSafety(unittest.TestCase):
    def test_duplicate_keys_nonfinite_and_size_limit(self):
        for raw in (b'{"a":1,"a":2}', b'{"n":NaN}', b'{"n":1e400}', b'{}' + b' ' * 262144):
            with self.assertRaises(ValueError):
                REPORT["load"](io.BytesIO(raw))

    def test_bad_input_no_diagnostic_echo_or_partial_results(self):
        for payload, flags in (
            (b'{"name":"private"}', ["--sway", "-"]),
            (b'{"private":false}', ["--probe", "-", "--panel", PANEL]),
            (b'{}', ["--sway", "-", "--probe", "-"]),
            (b'{}', ["--panel", "-", "--panel", PANEL]),
            (b'', []),
        ):
            run = cli(payload, *flags)
            self.assertEqual(run.returncode, 2)
            self.assertFalse(run.stdout)
            self.assertNotIn(b"private", run.stderr)
            self.assertNotIn(b"Traceback", run.stderr)

    def test_malformed_observations_are_rejected_cleanly(self):
        data = observations()
        rows = data["frames"][1]["planes"]
        rows.append(dict(rows[0], type="cursor"))
        run = cli(json.dumps(data).encode(), "--observations", "-")
        self.assertEqual(run.returncode, 2)
        self.assertFalse(run.stdout)
        self.assertNotIn(b"Traceback", run.stderr)
        for field, value in (
            ("plane", True), ("fb", 0), ("crtc", -1),
            ("origin", [False, 0]), ("source_xywh", [0, False, 1920, 1080]),
        ):
            data = observations()
            data["frames"][0]["planes"][0][field] = value
            with self.assertRaises(ValueError):
                REPORT["observations"](data)
        for flags in (-1, 0x1f, True, "15"):
            data = observations()
            data["frames"][0]["feedback"][2] = flags
            with self.assertRaises(ValueError):
                REPORT["observations"](data)


if __name__ == "__main__":
    unittest.main()
