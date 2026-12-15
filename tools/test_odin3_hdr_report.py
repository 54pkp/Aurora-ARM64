"""Offline HDR and scanout evidence. No compositor, device or account needed."""

import io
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
