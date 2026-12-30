"""Offline exact patch-order and geometry contract for experimental underscan.

No compositor, device, compiler, network, or temporary extraction is needed.
The Fraction geometry oracle is independent of C execution. The explicit
manual CI path also links the real private wlroots library for a pure native
helper test; actual presentation and input/receipt integration remain separate.
"""
import hashlib
import math
import re
import tarfile
import unittest
from fractions import Fraction as Q
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
PACK = ROOT / "packaging/odin3/experiments"
ARCHIVE = PACK / "vendor/wlroots-0.20.2.tar.gz"
WLR_HASH = "972c7ac44b17828f4702bfae7cd8347346a3fb5b2c1076cfa2c3fcedac5ec343"
SCENE = "types/scene/wlr_scene.c"
HEADER = "include/wlr/types/wlr_scene.h"
LIMIT = (2**31 - 1) // 4
HUNK = re.compile(rb"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@[^\n]*\n")
ORDER = ("rotation", "game-capture", "underscan")


def require(test, reason):
    if not test:
        raise ValueError(reason)


def require_underscan_workflow_isolated(workflow):
    """Admission is explicit manual dispatch only, never the normal lane."""
    trigger = (
        "  workflow_dispatch:\n"
        "    inputs:\n"
        "      underscan_compile:\n"
        '        description: "Compile the isolated underscan experiment (no artifacts or deployment)"\n'
        "        required: false\n"
        "        type: boolean\n"
        "        default: false\n"
    )
    enable = "${{ github.event_name == 'workflow_dispatch' && inputs.underscan_compile == true }}"
    skip = "${{ !(github.event_name == 'workflow_dispatch' && inputs.underscan_compile == true) }}"
    require(workflow.count(trigger) == 1, "explicit boolean default-off dispatch required")
    require(workflow.count("      UNDERSCAN_COMPILE: " + enable + "\n") == 1,
            "push or absent/false dispatch input must never enable experiment")
    require(not re.search(r"(?m)^\s*(?:export\s+)?UNDERSCAN_COMPILE=", workflow),
            "run script must not override dispatch admission")
    matches = list(re.finditer(
        r'^ {10}if \[\[ "\$UNDERSCAN_COMPILE" == "true" \]\]; then\n(.*?)^ {10}fi\n',
        workflow, re.M | re.S))
    require(len(matches) == 3, "scene, Sway and compile exit must be explicitly gated")
    wlr, sway, finish = matches
    outside = re.sub(
        r'^ {10}if \[\[ "\$UNDERSCAN_COMPILE" == "true" \]\]; then\n.*?^ {10}fi\n',
        "", workflow, flags=re.M | re.S)
    for path, guard in (
        ("wlroots-0.20.2-underscan.patch", wlr),
        ("sway-1.12-underscan.patch", sway),
        ("aurora-output-viewport-v1.xml", sway),
    ):
        require(path in guard.group(1) and path not in outside,
                "experiment patch/protocol outside its explicit dispatch guard: " + path)
    require(workflow.index("wlr-capture-apply.log") < wlr.start() < wlr.end() < workflow.index("meson setup wlr-build"),
            "wlroots third layer must follow capture before private compile")
    require(workflow.index("sdr-tear-apply.log") < sway.start() < sway.end() < workflow.index("meson setup sway-build"),
            "Sway experiment must follow entire normal nine-layer chain before compile")
    require(workflow.index("meson compile -C sway-build") < finish.start() < finish.end()
            < workflow.index("meson install -C sway-build"),
            "experiment must finish after compile and before any Sway install/package")
    for text in ("wayland-scanner server-header", "wayland-scanner private-code",
                 "tools/test_odin3_underscan_scene.py", "tools/test_odin3_underscan_owner.py",
                 "tools/test_odin3_underscan_input.py"):
        require(text in sway.group(1) and text not in outside,
                "experimental validation must remain dispatch-only: " + text)
    # Pin the actual FULL Sway patch, not merely a valid historical prefix.
    # The input suite independently verifies the old OWNER/INPUT/RELEASE
    # byte prefixes plus the exact new GESTURES layer.
    patch_hash = hashlib.sha256((PACK / "sway-1.12-underscan.patch").read_bytes()).hexdigest()
    pin = f'            echo "{patch_hash}  $underscan_patch" | sha256sum -c -\n'
    verify = '            patch --batch --forward --fuzz=0 --binary -p1 -d "sway-$SWAY_REV" < "$underscan_patch" | tee underscan-apply.log'
    commands = [pin] + [f"            python3 -B tools/test_odin3_underscan_{name}.py\n"
                        for name in ("scene", "owner", "input")] + [verify]
    require(all(sway.group(1).count(cmd) == 1 and cmd not in outside for cmd in commands),
            "full patch hash and all three actual offline suites must be dispatched once")
    require([sway.group(1).index(cmd) for cmd in commands] ==
            sorted(sway.group(1).index(cmd) for cmd in commands),
            "full pin and offline suites must run before strict Sway apply")
    require("exit 0" in finish.group(1) and "INPUT_NOT_INTEGRATED" in finish.group(1),
            "no experimental Sway install/packaging or claim of integrated input")
    native = finish.group(1)
    # The compile/link and actual execution belong to the same manual-only
    # private build, after its scanner/Meson proof and before experimental exit.
    # Bind pipefail to this primary build; the independent ordinary
    # variant also enables pipefail but cannot prove this pipeline's exit.
    primary = workflow[:finish.end()]
    require("          set -euo pipefail\n" in primary[:wlr.start()] and
            not re.search(r"(?m)^\s*set\s+\+(?:e|o\s+pipefail)(?:\s|$)", primary),
            "native test pipeline must propagate an actual failing executable")
    native_steps = (
        'test "$(pkg-config --variable=prefix wlroots-0.20)" = "$prefix"',
        'test "$(pkg-config --variable=libdir wlroots-0.20)" = "$prefix/lib64"',
        'native_test="$PWD/test-underscan-native"',
        'cc -std=gnu11 -Wall -Wextra -Werror -O2 -fno-fast-math -Wl,-z,now',
        '$(pkg-config --cflags wlroots-0.20 wayland-server) tools/test-odin3-underscan.c',
        '-o "$native_test" "$prefix/lib64/libwlroots-0.20.so" -lm',
        'test -x "$native_test"',
        'readelf -h "$native_test" | grep -E',
        "readelf -d \"$native_test\" | grep -F 'Shared library: [libwlroots-0.20.so]'",
        'readelf --dyn-syms --wide "$native_test" > underscan-native-symbols.log',
        'for symbol in wlr_scene_underscan_validate wlr_scene_underscan_forward wlr_scene_underscan_inverse wlr_box_transform wlr_fbox_transform wlr_output_transform_invert; do',
        'grep -E " UND[[:space:]]+${symbol}(@[^[:space:]]+)?([[:space:]]+[(][0-9]+[)])?[[:space:]]*$" underscan-native-symbols.log',
        'LD_LIBRARY_PATH="$prefix/lib64" ldd "$native_test" > underscan-native-dependencies.log',
        'grep -F "libwlroots-0.20.so => $prefix/lib64/libwlroots-0.20.so " underscan-native-dependencies.log',
        "if grep 'not found' underscan-native-dependencies.log; then exit 1; fi",
        'sha256sum tools/test-odin3-underscan.c "$native_test" "$prefix/lib64/libwlroots-0.20.so"',
        'LD_LIBRARY_PATH="$prefix/lib64" "$native_test" | tee underscan-native-result.log',
        "grep -Ex '^UNDERSCAN_NATIVE_C_PASS checks=[1-9][0-9]*$' underscan-native-result.log",
        'compositor/device runtime NOT_RUN',
    )
    # The prefix check already exists before Sway on the ordinary path.
    # All the new native-only tokens (other than this reused prefix check)
    # must stay inside the final experimental guard.
    for i, text in enumerate(native_steps):
        require(native.count(text) == 1 and (i == 0 or text not in outside),
                "native test must be explicit private compile/run/link proof: " + text)
    require([native.index(text) for text in native_steps] ==
            sorted(native.index(text) for text in native_steps),
            "private compile/load/actual runtime evidence order")
    require(native.index(native_steps[-1]) < native.index("exit 0"),
            "native test must finish before experimental exit")
    wlr_pin = hashlib.sha256(patch_bytes("underscan")).hexdigest()
    require(f'echo "{wlr_pin}  $wlr_underscan_patch" | sha256sum -c -' in wlr.group(1),
            "wrong full WLR patch pin")
    for cmd in ('python3 -B tools/test_odin3_underscan_input.py --native-recipients "$PWD/underscan-recipient-fixture" cc',
                'for fn in wlr_odin_gesture_begin wlr_odin_gesture_update wlr_odin_gesture_end; do'):
        require(native.count(cmd) == 1 and cmd not in outside and native.index(cmd) < native.index("exit 0"),
                "recipient checks must remain in the manual matched build")
    upload = "      - uses: actions/upload-artifact@v7\n"
    require(workflow.count(upload) == 2 and workflow.count(upload + "        if: " + skip + "\n") == 2,
            "all artifact uploads must explicitly exclude the experiment")
    variants = "      - name: Compare independent touch and composition changes against the rotation build\n"
    require(workflow.count(variants + "        if: " + skip + "\n") == 1,
            "normal variant/package path must never run in experiment")


def patch_bytes(name):
    return (PACK / f"wlroots-0.20.2-{name}.patch").read_bytes()


def vendor_files():
    require(hashlib.sha256(ARCHIVE.read_bytes()).hexdigest() == WLR_HASH,
            "unexpected vendor bytes")
    out = {}
    with tarfile.open(ARCHIVE, "r:gz") as archive:
        for member in archive:
            p = PurePosixPath(member.name)
            require(not p.is_absolute() and ".." not in p.parts
                    and p.parts[0] == "wlroots-0.20.2", "unsafe archive member")
            if member.isfile():
                name = PurePosixPath(*p.parts[1:]).as_posix()
                require(name not in out, "duplicate archive file")
                out[name] = archive.extractfile(member).read()
    return out


def patch_path(line, prefix):
    require(line.endswith(b"\n") and line.startswith(prefix), "bad file header")
    name = line[len(prefix):-1].decode("utf-8")
    p = PurePosixPath(name)
    require(not p.is_absolute() and ".." not in p.parts and name == p.as_posix(),
            "unsafe patch path")
    return name


def apply_exact(files, raw):
    """Apply real unified hunks at exact offsets; never search or fuzz."""
    require(raw.endswith(b"\n") and b"\r" not in raw, "patch must be LF")
    result = dict(files)
    lines = raw.splitlines(keepends=True)
    seen = set()
    i = 0
    while i < len(lines):
        while i < len(lines) and lines[i].startswith(
                (b"diff --git ", b"new file mode ", b"index ")):
            i += 1
        require(i + 1 < len(lines), "missing file header")
        new_file = lines[i] == b"--- /dev/null\n"
        name = patch_path(lines[i+1], b"+++ b/")
        require(name not in seen, "duplicate file")
        seen.add(name)
        if new_file:
            require(name not in result, "new file already exists")
            src = []
        else:
            require(patch_path(lines[i], b"--- a/") == name and name in result,
                    "old file missing/mismatched")
            src = result[name].splitlines(keepends=True)
        i += 2
        out, cursor, hunks = [], 0, 0
        while i < len(lines) and lines[i].startswith(b"@@ "):
            m = HUNK.fullmatch(lines[i])
            require(m is not None, "invalid hunk header")
            os, oc, ns, nc = [int(x or b"1") for x in m.groups()]
            oi, ni = os - (oc != 0), ns - (nc != 0)
            require(cursor <= oi <= len(src), "old offset")
            out.extend(src[cursor:oi])
            require(len(out) == ni, "new offset")
            cursor = oi
            i += 1
            old_count = new_count = 0
            while old_count < oc or new_count < nc:
                require(i < len(lines) and (lines[i][:1] in (b" ", b"-", b"+")
                        or lines[i] == b"\n"), "truncated/bad hunk")
                # Existing signed game-capture diffs use GNU patch's blank
                # context spelling. It still must match an exact blank source
                # line and consumes exactly one old and one new line.
                mark, value = ((b" ", b"\n") if lines[i] == b"\n"
                               else (lines[i][:1], lines[i][1:]))
                if mark != b"+":
                    require(cursor < len(src) and src[cursor] == value,
                            f"{name}: exact context mismatch at {cursor+1}")
                    cursor += 1
                    old_count += 1
                if mark != b"-":
                    out.append(value)
                    new_count += 1
                require(old_count <= oc and new_count <= nc, "hunk size")
                i += 1
            hunks += 1
        require(hunks > 0, "empty patch file")
        out.extend(src[cursor:])
        result[name] = b"".join(out)
    require(seen, "empty patch")
    return result, seen


def chain(files, order=ORDER):
    require(tuple(order) == ORDER, "only the pinned patch order is permitted")
    changed = []
    for name in order:
        files, touched = apply_exact(files, patch_bytes(name))
        changed.append(touched)
    return files, changed


def valid(box, width, height):
    x, y, w, h = box
    return (0 < width <= LIMIT and 0 < height <= LIMIT
            and 0 < w <= width and 0 < h <= height
            and x == (width-w)//2 and y == (height-h)//2
            and abs(w*height-h*width) <= max(width, height)//2)


def half_open(x, y, bounds):
    l, t, w, h = bounds
    return l <= x < l+w and t <= y < t+h


def forward(box, width, height, x, y):
    if not valid(box,width,height) or not half_open(x,y,(0,0,width,height)):
        return None
    l,t,w,h=box
    return l+Q(x)*w/width, t+Q(y)*h/height


def inverse(box,width,height,x,y):
    if not valid(box,width,height) or not half_open(x,y,box):
        return None
    l,t,w,h=box
    return (Q(x)-l)*width/w,(Q(y)-t)*height/h


def bounds(box, width,height, rect, scale, outward):
    l,t,w,h=box
    x1,y1,x2,y2=rect
    x1,x2=[max(0,min(width,Q(v)*scale)) for v in (x1,x2)]
    y1,y2=[max(0,min(height,Q(v)*scale)) for v in (y1,y2)]
    if x1>=x2 or y1>=y2:
        return None
    x1,x2=[l+v*w/width for v in (x1,x2)]
    y1,y2=[t+v*h/height for v in (y1,y2)]
    if outward:
        left,top,right,bottom=math.floor(x1)-1,math.floor(y1)-1,math.ceil(x2)+1,math.ceil(y2)+1
    else:
        left,top,right,bottom=math.ceil(x1)+1,math.ceil(y1)+1,math.floor(x2)-1,math.floor(y2)-1
    left,top,right,bottom=max(l,left),max(t,top),min(l+w,right),min(t+h,bottom)
    return (left,top,right-left,bottom-top) if left<right and top<bottom else None


def rotate(box,width,height,turn):
    # The actual wlroots wlr_box_transform convention; one transform only.
    x,y,w,h=box
    return ((x,y,w,h),(height-y-h,x,h,w),
            (width-x-w,height-y-h,w,h),(y,width-x-w,h,w))[turn]


def contains(outer,inner):
    x,y,w,h=outer
    a,b,c,d=inner
    return x<=a and y<=b and a+c<=x+w and b+d<=y+h


def centered(width,height,scale):
    # Test data only, not a claim about the real control's percentages.
    if width>=height:
        w=math.floor(Q(width)*scale+Q(1,2))
        h=math.floor(Q(w)*height/width+Q(1,2))
    else:
        h=math.floor(Q(height)*scale+Q(1,2))
        w=math.floor(Q(h)*width/height+Q(1,2))
    return (width-w)//2,(height-h)//2,w,h


class UnderscanPatchTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.vendor=vendor_files()
        cls.final,cls.touched=chain(cls.vendor)
        cls.scene=cls.final[SCENE].decode()
        cls.header=cls.final[HEADER].decode()

    def test_actual_chain_only_scene_and_recipient_files(self):
        allowed = {SCENE, HEADER, "types/wlr_pointer_gestures_v1.c",
                   "include/wlr/types/wlr_pointer_gestures_v1.h",
                   "types/data_device/wlr_drag.c", "include/wlr/types/wlr_data_device.h"}
        self.assertEqual(self.touched[-1],allowed)
        two,_=apply_exact(self.vendor,patch_bytes("rotation"))
        two,_=apply_exact(two,patch_bytes("game-capture"))
        self.assertEqual({p for p in self.final if self.final[p]!=two[p]}, allowed)
        self.assertIn(b"wlr_vk_game_frame_begin", self.final["render/vulkan/game_capture.c"])
        self.assertIn("odin_rotation",self.scene)
        workflow=(ROOT/".github/workflows/odin3-rotation.yml").read_text(encoding="utf-8")
        self.assertIn(WLR_HASH,workflow)
        require_underscan_workflow_isolated(workflow)
        for old,new in (
            (hashlib.sha256((PACK / "sway-1.12-underscan.patch").read_bytes()).hexdigest(),
             "1171c0b3bcaa343e0c380517f4f22a4eea0b15c4960a9502a50e466789717174"),
            ("            python3 -B tools/test_odin3_underscan_input.py\n",
             "            # python3 -B tools/test_odin3_underscan_input.py\n"),
            ("            python3 -B tools/test_odin3_underscan_input.py\n",
             "            python3 -B tools/test_odin3_underscan_input.py\n"
             "            python3 -B tools/test_odin3_underscan_input.py\n"),
            ("default: false", "default: true"),
            ("github.event_name == 'workflow_dispatch' && inputs.underscan_compile == true",
             "inputs.underscan_compile == true"),
            ('if [[ "$UNDERSCAN_COMPILE" == "true" ]]; then',
             'if [[ "$UNDERSCAN_COMPILE" == "false" ]]; then'),
            ("      - uses: actions/upload-artifact@v7\n        if:",
             "      - uses: actions/upload-artifact@v7\n        # if:"),
            ("            exit 0\n          fi\n          meson install -C sway-build",
             "          fi\n          meson install -C sway-build"),
            ('LD_LIBRARY_PATH="$prefix/lib64" "$native_test" | tee underscan-native-result.log',
             'echo "UNDERSCAN_NATIVE_C_PASS checks=1" | tee underscan-native-result.log'),
            ('-o "$native_test" "$prefix/lib64/libwlroots-0.20.so" -lm',
             '-o "$native_test" -lwlroots-0.20 -lm'),
            ('grep -F "libwlroots-0.20.so => $prefix/lib64/libwlroots-0.20.so " underscan-native-dependencies.log',
             'true # unchecked private native dependency'),
            ("          set -euo pipefail\n", "          set -eu\n"),
            ('grep -E " UND[[:space:]]+${symbol}(@[^[:space:]]+)?([[:space:]]+[(][0-9]+[)])?[[:space:]]*$" underscan-native-symbols.log',
             'grep -F "$symbol" underscan-native-symbols.log'),
        ):
            mutated=workflow.replace(old,new,1)
            self.assertNotEqual(mutated,workflow)
            with self.subTest(mutation=old),self.assertRaises(ValueError):
                require_underscan_workflow_isolated(mutated)
        # A valid native invocation copied outside the guard is still a failure.
        escaped = workflow + '\n          LD_LIBRARY_PATH="$prefix/lib64" "$native_test" | tee underscan-native-result.log\n'
        with self.assertRaises(ValueError):
            require_underscan_workflow_isolated(escaped)

    def test_source_less_drag_rejection_is_bounded_to_unstarted(self):
        # The signed vendor and gesture prefix cannot be silently replaced.
        patch=patch_bytes("underscan")
        self.assertEqual(hashlib.sha256(patch[:33555]).hexdigest(),
                         "706bb6f28f0de29122bc04dca0b95a6e66f0a149d2de1831d369618aef0f0bbd")
        drag=self.final["types/data_device/wlr_drag.c"].decode()
        reject=drag.split("void wlr_odin_drag_reject_unstarted(",1)[1].split("static void drag_handle_pointer_enter(",1)[0]
        self.assertIn("!drag || drag->started || drag->cancelling",reject)
        self.assertIn("wlr_data_source_destroy(drag->source)",reject)
        self.assertIn("drag_destroy(drag)",reject)
        cleanup=drag.split("static void drag_destroy(",1)[1].split("void wlr_odin_drag_reject_unstarted(",1)[0]
        self.assertIn("if (drag->source)",cleanup)
        self.assertIn("drag_icon_destroy(drag->icon)",cleanup)

    def test_native_c_uses_exported_helper_symbols_and_no_compositor(self):
        c = (ROOT / "tools/test-odin3-underscan.c").read_text(encoding="utf-8")
        self.assertIn("#include <wlr/types/wlr_scene.h>", c)
        for symbol in ("wlr_scene_underscan_validate", "wlr_scene_underscan_forward",
                       "wlr_scene_underscan_inverse", "wlr_box_transform",
                       "wlr_fbox_transform", "wlr_output_transform_invert"):
            self.assertRegex(c, r"\b" + symbol + r"\s*\(")
            self.assertNotRegex(c, r"(?m)^\s*(?:static\s+)?(?:inline\s+)?(?:bool|void)\s+" + symbol + r"\s*\(")
            self.assertNotRegex(c, r"(?m)^\s*#\s*define\s+" + symbol + r"\b")
        for probe in ("nextafter", "NAN", "INFINITY", "INT_MAX / 4",
                      "WL_OUTPUT_TRANSFORM_90", "WL_OUTPUT_TRANSFORM_180",
                      "WL_OUTPUT_TRANSFORM_270", "scale_and_rotation",
                      "invalid_inputs", "expect_rejected", "roundtrip_and_edges"):
            self.assertIn(probe, c)
        self.assertIn('printf("UNDERSCAN_NATIVE_C_PASS checks=%u\\n", checks)', c)
        for forbidden in ("wl_display_create", "wlr_backend_autocreate", "wlr_output_commit_state",
                          "wlr_scene_create", "wlr_seat_create"):
            self.assertNotIn(forbidden, c)

    def test_wrong_order_and_wrong_context_rejected(self):
        for bad in (("underscan","rotation","game-capture"),
                    ("rotation","underscan","game-capture"),("rotation","underscan")):
            with self.subTest(order=bad),self.assertRaises(ValueError):
                chain(self.vendor,bad)
        with self.assertRaises(ValueError):
            apply_exact(self.vendor,patch_bytes("underscan"))
        after,_=apply_exact(self.vendor,patch_bytes("rotation"))
        after,_=apply_exact(after,patch_bytes("game-capture"))
        broken=dict(after)
        broken[SCENE]=b"\n"+broken[SCENE]
        with self.assertRaises(ValueError):
            apply_exact(broken,patch_bytes("underscan"))
        with self.assertRaises(ValueError):
            apply_exact(after,patch_bytes("underscan").replace(b"\n",b"\r\n"))
        with self.assertRaises(ValueError):
            apply_exact(self.final,patch_bytes("underscan"))

    def test_real_source_call_sites_and_boundaries(self):
        s,h=self.scene,self.header
        for name in ("validate","forward","inverse"):
            self.assertIn("bool wlr_scene_underscan_"+name,h)
            self.assertIn("bool wlr_scene_underscan_"+name,s)
        self.assertIn("const struct wlr_box *underscan;",h)
        self.assertIn("inner->x != (width - inner->width) / 2",s)
        self.assertIn("int64_t diff = (int64_t)inner->width * height",s)
        self.assertIn("x < lo_x || x >= hi_x || y < lo_y || y >= hi_y",s)
        self.assertIn("!isfinite(x) || !isfinite(y)",s)
        self.assertIn("underscan_region(region, data->underscan",s)
        self.assertIn("underscan_axis(((double)box->x + box->width)",s)
        self.assertIn("logical_to_buffer_coords(&opaque, data, false)",s)
        self.assertIn("logical_to_buffer_coords(&render_region, data, true)",s)
        self.assertIn("logical_to_buffer_coords(&opaque, &render_data, false)",s)
        self.assertEqual(s.count("if (scene_output_project_damage(scene_output, &output_damage))"),2)
        self.assertIn("wlr_damage_ring_add(&scene_output->damage_ring, &full)",s)
        self.assertIn("if (render_data.underscan == NULL && options->color_transform == NULL",s)
        self.assertIn("output->software_cursor_locks <= 0",s)
        self.assertIn("output->hardware_cursor != NULL",s)
        self.assertIn("scene_underscan_render_cursors(&render_data);",s)
        self.assertIn("wlr_output_add_software_cursors_to_render_pass(output, render_pass, &render_data.damage);",s)
        self.assertIn("cursor->x - cursor->hotspot_x * sx",s)
        self.assertIn("wlr_box_contains_point(in, cursor->x, cursor->y)",s)
        self.assertIn("wlr_box_intersection(&clip, &box, in)",s)
        self.assertIn("wlr_output_transform_invert(data->transform)",s)
        self.assertIn("if (!scene_underscan_prepare(&render_data, options->underscan",s)

    def test_geometry_roundtrip_black_edges_and_rotations(self):
        for width,height in ((1920,1080),(1080,1920),(1281,721),(721,1281),
                             (800,600),(640,480),(LIMIT,LIMIT-1)):
            for zoom in (Q(1),Q(24,25),Q(9,10),Q(3,4),Q(1,2)):
                box=centered(width,height,zoom)
                self.assertTrue(valid(box,width,height),(width,height,box))
                for x in (Q(0),Q(1,4),Q(width,2),Q(width)-Q(1,256)):
                    for y in (Q(0),Q(1,4),Q(height,2),Q(height)-Q(1,256)):
                        p=forward(box,width,height,x,y)
                        self.assertTrue(half_open(*p,box))
                        self.assertEqual(inverse(box,width,height,*p),(x,y))
                l,t,w,h=box
                for x,y in ((l-Q(1,256),t),(l+w,t),(l,t-Q(1,256)),(l,t+h)):
                    self.assertIsNone(inverse(box,width,height,x,y))
                for turn in range(4):
                    rot=rotate(box,width,height,turn)
                    dims=(height,width) if turn%2 else (width,height)
                    self.assertTrue(contains((0,0,*dims),rot))
                    self.assertEqual(rotate(rot,*dims,(-turn)%4),box)
                    # The other output remains identity, not a global transform.
                    other=(0,0,width,height)
                    self.assertEqual(forward(other,width,height,Q(3),Q(5)),(Q(3),Q(5)))

    def test_invalid_rect_and_nonfinite_domain(self):
        for box,width,height in (((0,0,0,100),100,100),
            ((0,0,101,100),100,100),((-1,0,80,80),100,100),
            ((10,10,60,80),100,100),((10,9,80,80),100,100),
            ((0,0,LIMIT+1,1),LIMIT+1,1),((0,0,1,1),0,1)):
            self.assertFalse(valid(box,width,height))
        box=(10,10,80,80)
        self.assertIsNone(forward(box,100,100,100,0))
        self.assertIsNone(forward(box,100,100,-Q(1,256),0))
        for value in (float("nan"),float("inf"),float("-inf")):
            self.assertIsNone(forward(box,100,100,value,0))
            self.assertIsNone(inverse(box,100,100,20,value))

    def test_outward_dirty_clip_inward_opacity_and_cursor(self):
        width,height=1281,721
        inner=centered(width,height,Q(22,25))
        self.assertTrue(valid(inner,width,height))
        for scale in (Q(1),Q(5,4),Q(3,2),Q(7,4),Q(2)):
            for rect in ((-100,-100,99999999,99999999),(0,0,10,10),
                         (10,10,200,300),(400,300,800,600),
                         (width,height,width+50,height+50),(-2,-2,0,0)):
                out=bounds(inner,width,height,rect,scale,True)
                opaque=bounds(inner,width,height,rect,scale,False)
                if out is None:
                    self.assertIsNone(opaque)
                    continue
                self.assertTrue(contains(inner,out))
                if opaque:
                    self.assertTrue(contains(out,opaque))
                for turn in range(4):
                    self.assertTrue(contains(rotate(inner,width,height,turn),
                                             rotate(out,width,height,turn)))
            # Dirty region for a full root cannot paint the letterbox.
            self.assertEqual(bounds(inner,width,height,(0,0,width,height),scale,True),inner)
        l,t,w,h=inner
        for anchor in ((Q(l),Q(t)),(Q(l+w,1)-Q(1,4),Q(t+h,1)-Q(1,4)),
                       (Q(l+w//2),Q(t+h//2))):
            for cw,ch,hx,hy in ((32,32,0,0),(64,48,15,20),(70,30,70,30)):
                x,y=anchor
                sx,sy=Q(w,width),Q(h,height)
                # Actual physical hotspot fixed; scaled shape contained by
                # unscaled damage (plus a sampling pixel in native path).
                left,top=x-hx*sx,y-hy*sy
                right,bottom=left+cw*sx,top+ch*sy
                self.assertLessEqual(x-hx,left)
                self.assertLessEqual(y-hy,top)
                self.assertLessEqual(right,x-hx+cw)
                self.assertLessEqual(bottom,y-hy+ch)
                self.assertEqual((left+hx*sx,top+hy*sy),anchor)


if __name__ == "__main__":
    unittest.main(verbosity=2)
