"""Offline exact application of the isolated Odin wlroots 0.20.2 live stack.

The signed DSI patch already applies after rotation and game-capture. Do not
make a second copy of that patch. No extraction, patch subprocess, build,
renderer, DRM, environment changes or device access is involved. Optionally
--wlroots-root compares every touched original to the pinned vendor archive.
"""
import argparse
import hashlib
import io
import re
import tarfile
import unittest
from pathlib import Path, PurePosixPath

EXP = Path(__file__).resolve().parents[1] / "packaging" / "odin3" / "experiments"
ARCHIVE = EXP / "vendor" / "wlroots-0.20.2.tar.gz"
ARCHIVE_SHA256 = "972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343"
STACK = ("rotation", "game-capture", "dsi-hdr")
EXPECTED = ((8, 33), (5, 6), (22, 84))
ROOT = None
HUNK = re.compile(rb"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(?: .*)?\n")


def patch_path(layer):
    return EXP / f"wlroots-0.20.2-{layer}.patch"


def checked_path(raw):
    path = raw.decode("ascii")
    if (not path or any(p in ("", ".", "..") for p in path.split("/"))
            or "\\" in path or ":" in path or str(PurePosixPath(path)) != path):
        raise ValueError(f"unsafe patch path {path!r}")
    return path


def parse_patch(raw):
    """Only the exact unified-diff dialect used by these signed source files."""
    if b"\r" in raw or not raw.endswith(b"\n"):
        raise ValueError("patch must use terminal LF")
    lines = raw.splitlines(keepends=True)
    files = {}
    i = 0
    while i < len(lines):
        git_header = None
        if lines[i].startswith(b"diff --git "):
            git_header = lines[i]
            i += 1
        new_mode = i < len(lines) and lines[i] == b"new file mode 100644\n"
        if new_mode:
            i += 1
        if i + 1 >= len(lines):
            raise ValueError("truncated file header")
        old, new = lines[i:i + 2]
        if not (old.startswith(b"--- a/") or old == b"--- /dev/null\n") or not new.startswith(b"+++ b/"):
            raise ValueError("invalid file headers")
        name = checked_path(new[6:-1])
        name_bytes = name.encode("ascii")
        created = old == b"--- /dev/null\n"
        if (name in files or (new_mode and not created)
                or (not created and old != b"--- a/" + name_bytes + b"\n")):
            raise ValueError("duplicate or mismatched file header: " + name)
        if git_header is not None and git_header != b"diff --git a/" + name_bytes + b" b/" + name_bytes + b"\n":
            raise ValueError("inconsistent git header: " + name)
        i += 2
        hunks = []
        while i < len(lines) and lines[i].startswith(b"@@ "):
            match = HUNK.fullmatch(lines[i])
            if not match:
                raise ValueError("invalid hunk: " + name)
            start, count, new_start, new_count = (
                int(match[1]), int(match[2] or b"1"), int(match[3]), int(match[4] or b"1"))
            if (start == 0 and count) or (new_start == 0 and new_count) or not (count or new_count):
                raise ValueError("invalid hunk range: " + name)
            i += 1
            before, after = [], []
            while len(before) < count or len(after) < new_count:
                if i == len(lines):
                    raise ValueError("truncated hunk: " + name)
                line = lines[i]
                i += 1
                # Git may omit the single context prefix on an empty line.
                # This is exactly one empty line on BOTH sides, never fuzz.
                if line == b"\n":
                    line = b" \n"
                if line[:1] not in (b" ", b"+", b"-"):
                    raise ValueError("invalid hunk body: " + name)
                if line[:1] != b"+":
                    before.append(line[1:])
                if line[:1] != b"-":
                    after.append(line[1:])
                if len(before) > count or len(after) > new_count:
                    raise ValueError("incorrect hunk count: " + name)
            hunks.append((start, count, new_start, new_count, before, after))
        if not hunks:
            raise ValueError("file has no hunks: " + name)
        files[name] = created, hunks
    if not files:
        raise ValueError("empty patch")
    return files


def apply_exact(raw, sources):
    """Return a fresh map; match old AND new stated coordinates, no search."""
    files = parse_patch(raw)
    changes = {}
    total_hunks = 0
    for name, (created, hunks) in files.items():
        if name not in sources or created != (sources[name] is None):
            raise ValueError("unverified new/existing file identity: " + name)
        data = sources[name]
        if not created and (b"\r" in data or not data.endswith(b"\n")):
            raise ValueError("original must use LF: " + name)
        before = [] if created else data.splitlines(keepends=True)
        cursor, output = 0, []
        for start, count, new_start, new_count, old, new in hunks:
            # A zero-length range denotes the position AFTER that old/new line.
            offset = start - bool(count)
            new_offset = new_start - bool(new_count)
            if offset < cursor or offset + count > len(before):
                raise ValueError(f"overlap/range: {name}:{start}")
            output.extend(before[cursor:offset])
            if len(output) != new_offset:
                raise ValueError(f"new coordinate mismatch: {name}:{new_start}")
            if before[offset:offset + count] != old:
                raise ValueError(f"old context/coordinate mismatch: {name}:{start}")
            output.extend(new)
            cursor = offset + count
            total_hunks += 1
        output.extend(before[cursor:])
        changes[name] = b"".join(output)
    return {**sources, **changes}, (len(files), total_hunks)


def originals(paths, root=None):
    """Read only named regular members, never extract or follow archive links."""
    raw = ARCHIVE.read_bytes()
    if hashlib.sha256(raw).hexdigest() != ARCHIVE_SHA256:
        raise ValueError("wrong upstream archive")
    result = {}
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as archive:
        by_name = {}
        for member in archive.getmembers():
            if member.name in by_name:
                raise ValueError("duplicate archive member: " + member.name)
            by_name[member.name] = member
        for name in paths:
            member = by_name.get("wlroots-0.20.2/" + name)
            if member is None:
                result[name] = None
                continue
            if not member.isfile():
                raise ValueError("not an original regular file: " + name)
            with archive.extractfile(member) as stream:
                result[name] = stream.read()
    if root is not None:
        root = root.resolve(strict=True)
        for name, expected in result.items():
            path = root / name
            path.resolve().relative_to(root)
            if path.is_symlink():
                raise ValueError("unexpected source link: " + name)
            actual = path.read_bytes() if path.exists() else None
            if actual != expected:
                raise ValueError("local original differs from pinned archive: " + name)
    return result


def compact(source):
    text = source.decode("utf-8")
    return " ".join(re.sub(r"//[^\n]*|/\*[\s\S]*?\*/", "", text).split())


class DsiLivePair(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.patches = [patch_path(layer).read_bytes() for layer in STACK]
        cls.parsed = [parse_patch(patch) for patch in cls.patches]
        names = set().union(*cls.parsed)
        names.update(("meson.build", "render/vulkan/texture.c"))
        cls.original = originals(names, ROOT)
        cls.rotated, rotation_stats = apply_exact(cls.patches[0], cls.original)
        cls.captured, capture_stats = apply_exact(cls.patches[1], cls.rotated)
        cls.final, hdr_stats = apply_exact(cls.patches[2], cls.captured)
        cls.stats = rotation_stats, capture_stats, hdr_stats

    def test_exact_three_layer_application(self):
        self.assertRegex(self.original["meson.build"], rb"version: '0\.20\.2'")
        self.assertEqual(self.stats, EXPECTED)
        self.assertEqual(sum(hunks for _, hunks in self.stats), 123)
        self.assertEqual(self.original["render/vulkan/game_capture.c"], None)
        self.assertEqual(self.original["backend/drm/odin_dsi_native.h"], None)
        self.assertTrue(all(self.final[name] is not None for layer in self.parsed for name in layer))

    def test_reject_offset_overlap_new_coordinate_and_wrong_file(self):
        sources = {"f": b"first\nold\n\nlast\n", "new": None}
        valid = b"--- a/f\n+++ b/f\n@@ -2,2 +2,2 @@\n-old\n+fresh\n\n"
        image, stats = apply_exact(valid, sources)
        self.assertEqual(image["f"], b"first\nfresh\n\nlast\n")
        self.assertEqual(stats, (1, 1))
        self.assertEqual(sources["f"], b"first\nold\n\nlast\n")
        for malformed in (
            valid.replace(b"-2,2 +2,2", b"-1,2 +1,2"),  # matching old text elsewhere is not enough
            valid.replace(b"+2,2", b"+3,2"),         # wrong postimage line
            valid.replace(b"-old", b"-OLD"),         # no context fuzz
            valid.replace(b"\n\n", b"\n last\n"),      # context line cannot be ignored
            valid + b"@@ -3 +3 @@\n \n",             # overlapping ranges
            valid.replace(b"-2,2", b"-2,3"),          # inaccurate count
            valid + valid,                            # duplicate file header
            valid.replace(b"a/f", b"a/../f").replace(b"b/f", b"b/../f"),
            valid.replace(b"\n", b"\r\n"),
            b"--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+fresh\n",
            b"--- a/new\n+++ b/new\n@@ -1 +1 @@\n-old\n+fresh\n",
            b"--- a/unlisted\n+++ b/unlisted\n@@ -1 +1 @@\n-old\n+fresh\n",
        ):
            with self.subTest(malformed=malformed), self.assertRaises(ValueError):
                apply_exact(malformed, sources)
        created = b"diff --git a/new b/new\nnew file mode 100644\n--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+new\n"
        self.assertEqual(apply_exact(created, sources)[0]["new"], b"new\n")
        self.assertIsNone(sources["new"])

    def test_existing_capture_and_native_multiplane_import_unchanged(self):
        independent_hdr, stats = apply_exact(self.patches[2], self.rotated)
        self.assertEqual(stats, EXPECTED[2])
        shared = set(self.parsed[1]) & set(self.parsed[2])
        self.assertEqual(shared, {"include/render/vulkan.h"})
        for name in self.parsed[1]:
            if name not in shared:
                self.assertEqual(self.final[name], self.captured[name], name)
        # Actual disjoint signed deltas in the sole overlapping file, not
        # just successful hunk counts: both exact declarations survived.
        header = self.final["include/render/vulkan.h"]
        declaration = b"void vulkan_game_frame_renderer_finish(struct wlr_vk_renderer *renderer);\n"
        self.assertEqual(header.count(declaration), 1)
        self.assertEqual(header.replace(declaration, b"", 1), independent_hdr["include/render/vulkan.h"])
        self.assertEqual(header.count(b"WLR_VK_TEXTURE_TRANSFORM_ODIN_650 = 5,"), 1)
        for name in self.parsed[2]:
            if name not in shared:
                self.assertEqual(self.final[name], independent_hdr[name], name)
        self.assertEqual(self.final["render/vulkan/texture.c"], self.original["render/vulkan/texture.c"])
        texture = self.final["render/vulkan/texture.c"]
        for n in range(4):
            self.assertIn(f"VK_IMAGE_ASPECT_MEMORY_PLANE_{n}_BIT_EXT".encode(), texture)
        self.assertIn(b"unsigned mem_count = disjoint ? plane_count : 1u;", texture)
        # The PRIVATE capture readback is stricter than normal texture import.
        capture = self.final["render/vulkan/game_capture.c"]
        for gate in (b"dma->n_planes != 1", b"VK_MEMORY_PROPERTY_PROTECTED_BIT",
                     b"return observed == props.memoryTypeBits;",
                     b"!sync->acquire_timeline || !sync->release_merger",
                     b"wlr_linux_drm_syncobj_v1_state_signal_release_with_buffer",
                     b"surface->current.buffer != client->source", b"vkGetFenceStatus"):
            self.assertIn(gate, capture)
        self.assertNotIn(b"wlr_output_read_pixels", capture)
        self.assertNotIn(b"wlr_scene_output_commit", capture)
        # Sway is not applied here. Its pre-existing private authority must
        # remain in that source patch; this does not test live authentication.
        sway = (EXP / "sway-1.12-game-capture.patch").read_bytes()
        for gate in (b"!odin_menu_trusted(wl_resource_get_client(cap->resource))",
                     b"focused_surface != cap->surface", b"!scope_matches(cap)",
                     b"peer(client) != cap->owner", b"pin_pid(cap->game)", b"F_SEAL_WRITE"):
            self.assertIn(gate, sway)

    def test_distinct_flags_reset_copy_and_shader_abi(self):
        header = self.final["include/types/wlr_output.h"]
        expected = {b"ROTATE_90": 29, b"ROTATE_270": 30, b"DSI_HDR_LUT": 28,
                    b"NATIVE_UNIFORM": 27, b"NATIVE_PQ": 26, b"NATIVE_SRGB": 25,
                    b"NATIVE_G22_709": 24}
        found = re.findall(rb"(?m)^#define OUTPUT_ODIN_(\w+) \(1u << (\d+)\)$", header)
        self.assertEqual(len(found), len(expected))
        self.assertEqual({name: int(bit) for name, bit in found}, expected)
        self.assertEqual(len(set(expected.values())), len(expected))
        state = compact(self.final["types/output/state.c"])
        mask = "OUTPUT_ODIN_ROTATION | OUTPUT_ODIN_DSI_HDR_LUT | OUTPUT_ODIN_NATIVE_LUT"
        self.assertIn(f"state->committed &= ~({mask});", state)
        self.assertIn(f"copy.committed |= src->committed & ({mask});", state)
        self.assertIn("copy.odin_dsi_auto_source = src->odin_dsi_auto_source;", state)
        shader = self.final["render/vulkan/shaders/texture.frag"]
        self.assertEqual(shader.count(b"#define TEXTURE_TRANSFORM_ODIN_650 5\n"), 1)
        self.assertIn(b"tex_transform = WLR_VK_TEXTURE_TRANSFORM_ODIN_650;", self.final["render/vulkan/pass.c"])
        atomic = self.final["backend/drm/atomic.c"]
        for name in (b"odin_dsi_hdr.h", b"odin_dsi_native.h"):
            self.assertEqual(atomic.count(b'#include "' + name + b'"\n'), 1)
        c = b"\n".join(self.final[name] for name in (
            "backend/drm/atomic.c", "backend/drm/drm.c", "backend/drm/odin_dsi_hdr.h",
            "backend/drm/odin_dsi_native.h", "types/output/state.c", "render/vulkan/game_capture.c"))
        # Definitions, not declarations or calls; the same native entry may
        # not accidentally be defined both by the original C file and header.
        for symbol in (b"odin_plane_rotations", b"atomic_commit", b"odin_set_pipeline",
                       b"odin_set_native_pipeline", b"drm_output_odin_hdr_ready",
                       b"drm_output_odin_native_ready", b"wlr_output_state_set_buffer",
                       b"wlr_vk_game_frame_begin", b"vulkan_game_frame_renderer_finish"):
            definitions = re.findall(rb"(?m)^[^\n;{}()]+\b" + symbol + rb"\s*\([^;{}]*\)\s*\{", c)
            self.assertEqual(len(definitions), 1, symbol)

    def test_four_tables_and_default_off_authority(self):
        native = compact(self.final["backend/drm/odin_dsi_native.h"])
        standard = compact(self.final["backend/drm/odin_dsi_hdr.h"])
        for body, other in ((native, 'standard && !strcmp(standard,"1")'),
                            (standard, 'native && !strcmp(native, "1")')):
            self.assertIn(other, body)
            for guard in ('WLR_ODIN_DSI', 'ARMADA_HDR_NITS', "!gate",
                          '"DSI-1"', "odin_color_pipeline_cap", "odin_takeover_clean_done",
                          "odin_stale_color_pipeline", "other->lease"):
                self.assertIn(guard, body)
        self.assertIn('strcmp(gate,"1")', native)
        self.assertIn('strcmp(gate, "1")', standard)
        drm = compact(self.final["backend/drm/drm.c"])
        self.assertIn('drm->odin_native_lab = native && strcmp(native, "1") == 0;', drm)
        self.assertIn('drm->odin_native_headroom = drm->odin_native_lab && headroom && strcmp(headroom, "1") == 0;', drm)
        self.assertIn('if (!enabled || strcmp(enabled, "1") != 0 || drm->iface != &atomic_iface', drm)
        policy = self.final["backend/drm/odin_native_policy.h"]
        names = re.findall(rb'case (ODIN_NATIVE_\w+): return "([^"]+\.lut)";', policy)
        self.assertEqual(names, [(b"ODIN_NATIVE_UNIFORM", b"uniform.lut"),
                                 (b"ODIN_NATIVE_PQ", b"pq2020-to-native.lut"),
                                 (b"ODIN_NATIVE_SRGB", b"srgb-to-native.lut"),
                                 (b"ODIN_NATIVE_G22_709", b"g22-709-to-native.lut")])
        digests = re.findall(rb'case (ODIN_NATIVE_\w+): return "([a-f0-9]{64})";', policy)
        self.assertEqual([name for name, _ in digests], [name for name, _ in names])
        self.assertEqual(len({value for _, value in digests}), 4)
        self.assertIn(b"return !strcmp(hash,digest);", policy)
        self.assertIn(b"if(lut[i].reserved) return false;", policy)
        self.assertIn("before.st_dev==after.st_dev && before.st_ino==after.st_ino", native)
        self.assertIn("before.st_nlink==1", native)
        self.assertIn("odin_native_tables(lut,ODIN_ENTRIES,kind)", native)
        self.assertIn("O_NOFOLLOW", native)
        self.assertIn(b"odin_native_blob[4][2]", self.final["include/backend/drm/drm.h"])

    def test_rollback_and_no_extra_uniform_repaint(self):
        atomic = compact(self.final["backend/drm/atomic.c"])
        self.assertIn("if (ok && !test_only) { drm_atomic_connector_apply_commit(conn_state); } else { drm_atomic_connector_rollback_commit(conn_state); }", atomic)
        self.assertIn("flags &= ~(DRM_MODE_PAGE_FLIP_EVENT | DRM_MODE_PAGE_FLIP_ASYNC); flags |= DRM_MODE_ATOMIC_TEST_ONLY;", atomic)
        self.assertIn("if (state->nonblock && !takeover && !test_only)", atomic)
        self.assertIn("if (k && (id == k->plane || id == k->op[0] || id == k->op[1])) { atom->failed = true;", atomic)
        drm = compact(self.final["backend/drm/drm.c"])
        self.assertIn("test_dev.nonblock = false;", drm)
        self.assertIn("!native_attempt && (state->committed & OUTPUT_ODIN_ROTATION)", drm)
        self.assertIn("if (withdrawal) native_plane->odin_native_withdraw_spent = true;", drm)
        scene = compact(self.final["types/scene/wlr_scene.c"])
        self.assertIn("if (render_data.odin_native_flag != OUTPUT_ODIN_NATIVE_UNIFORM) { if (render_data.odin_native_flag != scene_output->odin_native_last_flag) { scene_output_damage_whole(scene_output); } scene_output->odin_native_last_flag = render_data.odin_native_flag; }", scene)
        # This is not a latency measurement. It establishes the actual edge
        # guard and absence of a fresh wake in that uniform-frame branch.


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wlroots-root", type=Path, help="optional original unpacked 0.20.2 root")
    args, remaining = parser.parse_known_args()
    ROOT = args.wlroots_root
    unittest.main(argv=[__file__, *remaining])
