"""Pure-stdlib offline minimal structurally valid test APK builder & verifier for P04a.03/P04b sandbox QA.

Zero network dependencies and zero external SDK tools:
  - Generates a deterministic, valid ZIP container containing:
      1. Binary AXML ``AndroidManifest.xml`` declaring ``package="dev.agy.test.sandbox"``
         (AOSP ResourceTypes.h UTF-16LE string pool, resource ID map, namespaces, manifest/uses-sdk/application).
      2. Minimal Dalvik DEX 035 ``classes.dex`` with valid header, map_list, SHA-1 signature, and Adler-32 checksum.
      3. ``META-INF/MANIFEST.MF`` with verified base64 SHA-256 digests for archive entries.
  - Enforces sandbox naming (``dev.agy.test.*`` / ``invalid.agytest.*`` packages and ``agy-test-*.apk`` files)
    and exclusive ``O_CREAT|O_EXCL`` creation with guaranteed 100% cleanup helpers.
  - Note: Unsigned offline structural test fixture only; never pretends to be a signed production app.
"""

import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
import zipfile
import zlib

try:
    from safe_fs_guard import (
        SafetyViolationError,
        assert_safe_delete_path,
        is_forbidden_delete_path,
    )
except ImportError:
    from .safe_fs_guard import (  # type: ignore
        SafetyViolationError,
        assert_safe_delete_path,
        is_forbidden_delete_path,
    )

DEFAULT_PACKAGE = "dev.agy.test.sandbox"
DEFAULT_LABEL = "AGY Test Sandbox"
DEFAULT_VERSION_CODE = 1
DEFAULT_VERSION_NAME = "1.0.0"
DEFAULT_MIN_SDK = 24
DEFAULT_TARGET_SDK = 34
DEFAULT_FILENAME = "agy-test-sandbox.apk"

ANDROID_NAMESPACE_PREFIX = "android"
ANDROID_NAMESPACE_URI = "http://schemas.android.com/apk/res/android"

# AOSP ResourceTypes.h chunk types
RES_STRING_POOL_TYPE = 0x0001
RES_XML_TYPE = 0x0003
RES_XML_START_NAMESPACE_TYPE = 0x0100
RES_XML_END_NAMESPACE_TYPE = 0x0101
RES_XML_START_ELEMENT_TYPE = 0x0102
RES_XML_END_ELEMENT_TYPE = 0x0103
RES_XML_RESOURCE_MAP_TYPE = 0x0180

# AOSP Res_value data types
TYPE_STRING = 0x03
TYPE_INT_DEC = 0x10
NO_INDEX = 0xFFFFFFFF

# Official AOSP android.R.attr resource IDs (sorted ascending)
ANDROID_ATTR_RESOURCE_IDS = (
    ("label", 0x01010001),
    ("name", 0x01010003),
    ("minSdkVersion", 0x0101020C),
    ("versionCode", 0x0101021B),
    ("versionName", 0x0101021C),
    ("targetSdkVersion", 0x01010270),
)

# Dalvik DEX 035 constants
DEX_MAGIC = b"dex\n035\x00"
DEX_HEADER_SIZE = 0x70
DEX_ENDIAN_CONSTANT = 0x12345678
DEX_TYPE_HEADER_ITEM = 0x0000
DEX_TYPE_MAP_LIST = 0x1000

# Strict Android & sandbox naming rules
ANDROID_PACKAGE_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z0-9_]+)+$")
SANDBOX_PACKAGE_PREFIXES = ("dev.agy.test.", "invalid.agytest.")
SANDBOX_FILENAME_RE = re.compile(r"^agy-test-[A-Za-z0-9][A-Za-z0-9_.-]{0,63}\.apk$")
FIXED_ZIP_DATE_TIME = (2026, 1, 1, 0, 0, 0)
MAX_APK_READ_BYTES = 16 * 1024 * 1024


class ApkFixtureError(ValueError):
    """Raised when sandbox APK inputs, paths, or structural verification checks fail."""


def _require(condition, message):
    if not condition:
        raise ApkFixtureError(message)


def validate_sandbox_package(package):
    _require(isinstance(package, str) and len(package) <= 128, "invalid package type or length")
    _require(ANDROID_PACKAGE_RE.fullmatch(package) is not None, "invalid Android package syntax")
    _require(
        package == DEFAULT_PACKAGE or package.startswith(SANDBOX_PACKAGE_PREFIXES),
        "package must stay inside dev.agy.test.* or invalid.agytest.* sandbox namespace",
    )
    return package


def validate_sandbox_filename(name):
    _require(isinstance(name, str) and SANDBOX_FILENAME_RE.fullmatch(name) is not None,
             "sandbox APK filename must match agy-test-*.apk")
    return name


def _check_safe_path(path, *, is_dir=False):
    p = Path(path)
    _require(p.is_absolute() and ".." not in p.parts, "path must be absolute without traversal")
    if os.name == "nt":
        _require(not p.anchor.startswith("\\\\"), "network paths are not allowed")
    if is_dir:
        resolved = p.resolve(strict=True)
        s = resolved.lstat()
        _require(not (getattr(s, "st_file_attributes", 0) & 0x400), "reparse/symlink directory refused")
        _require(stat.S_ISDIR(s.st_mode), "non-directory target refused")
        return resolved
    # Resolve OS-level ancestor aliases (such as /home -> /var/home on Fedora Atomic/Bazzite),
    # while strictly refusing any symlink or reparse point at the leaf APK target itself.
    parent = p.parent.resolve(strict=True)
    ps = parent.lstat()
    _require(not (getattr(ps, "st_file_attributes", 0) & 0x400) and stat.S_ISDIR(ps.st_mode),
             "non-directory parent refused")
    leaf = parent / p.name
    if leaf.exists() or leaf.is_symlink():
        s = leaf.lstat()
        _require(not (getattr(s, "st_file_attributes", 0) & 0x400), "reparse/symlink file refused")
        _require(stat.S_ISREG(s.st_mode) and s.st_nlink == 1, "expected plain single-link regular file")
    return leaf


def _pack_chunk(chunk_type, header_size, payload, header_extra=b""):
    total = header_size + len(payload)
    _require(header_size == 8 + len(header_extra), "internal chunk header size mismatch")
    _require(total % 4 == 0, "AXML chunk must be 4-byte aligned")
    return struct.pack("<HHI", chunk_type, header_size, total) + header_extra + payload


def _encode_utf16_pool_string(text):
    _require(isinstance(text, str) and "\x00" not in text, "AXML string must be non-null str")
    encoded = text.encode("utf-16-le")
    code_units = len(encoded) // 2
    _require(code_units < 0x8000, "AXML string exceeds short UTF-16 length limit")
    return struct.pack("<H", code_units) + encoded + b"\x00\x00"


def build_binary_manifest(
    *,
    package=DEFAULT_PACKAGE,
    label=DEFAULT_LABEL,
    version_code=DEFAULT_VERSION_CODE,
    version_name=DEFAULT_VERSION_NAME,
    min_sdk=DEFAULT_MIN_SDK,
    target_sdk=DEFAULT_TARGET_SDK,
):
    """Build a minimal, AOSP-compliant binary AXML AndroidManifest.xml."""
    validate_sandbox_package(package)
    _require(isinstance(label, str) and 1 <= len(label) <= 128 and "\x00" not in label, "invalid app label")
    _require(type(version_code) is int and 1 <= version_code <= 0x7FFFFFFF, "invalid version_code")
    _require(isinstance(version_name, str) and 1 <= len(version_name) <= 64 and "\x00" not in version_name,
             "invalid version_name")
    _require(type(min_sdk) is int and 1 <= min_sdk <= 99, "invalid min_sdk")
    _require(type(target_sdk) is int and min_sdk <= target_sdk <= 99, "invalid target_sdk")

    # Indices 0..len(ANDROID_ATTR_RESOURCE_IDS)-1 map 1:1 with RES_XML_RESOURCE_MAP.
    strings = [name for name, _ in ANDROID_ATTR_RESOURCE_IDS]
    res_ids = [res_id for _, res_id in ANDROID_ATTR_RESOURCE_IDS]
    attr_index = {name: idx for idx, (name, _) in enumerate(ANDROID_ATTR_RESOURCE_IDS)}
    extra_index = {}

    def intern(value):
        if value in extra_index:
            return extra_index[value]
        idx = len(strings)
        strings.append(value)
        extra_index[value] = idx
        return idx

    idx_ns_prefix = intern(ANDROID_NAMESPACE_PREFIX)
    idx_ns_uri = intern(ANDROID_NAMESPACE_URI)
    idx_manifest = intern("manifest")
    idx_package_attr = intern("package")
    idx_uses_sdk = intern("uses-sdk")
    idx_application = intern("application")
    idx_package_val = intern(package)
    idx_version_name_val = intern(version_name)
    idx_label_val = intern(label)

    # 1. String pool chunk (UTF-16LE, flags=0)
    offsets = []
    blob = bytearray()
    for s in strings:
        offsets.append(len(blob))
        blob.extend(_encode_utf16_pool_string(s))
    pad_len = (4 - (len(blob) % 4)) % 4
    if pad_len:
        blob.extend(b"\x00" * pad_len)
    string_count = len(strings)
    strings_start = 28 + 4 * string_count
    pool_header_extra = struct.pack("<IIIII", string_count, 0, 0, strings_start, 0)
    pool_payload = struct.pack(f"<{string_count}I", *offsets) + bytes(blob)
    pool_chunk = _pack_chunk(RES_STRING_POOL_TYPE, 28, pool_payload, pool_header_extra)

    # 2. Resource ID map chunk
    res_map_chunk = _pack_chunk(RES_XML_RESOURCE_MAP_TYPE, 8, struct.pack(f"<{len(res_ids)}I", *res_ids))

    def pack_node(node_type, line_no, ext_bytes):
        node_extra = struct.pack("<II", line_no, NO_INDEX)
        return _pack_chunk(node_type, 16, ext_bytes, node_extra)

    def pack_attr(ns_idx, name_idx, data_type, data_val, raw_str_idx=NO_INDEX):
        return struct.pack("<IIIHBBI", ns_idx, name_idx, raw_str_idx, 8, 0, data_type, data_val)

    def pack_start_element(line_no, tag_idx, attrs):
        attr_ext = struct.pack("<IIHHHHHH", NO_INDEX, tag_idx, 20, 20, len(attrs), 0, 0, 0)
        return pack_node(RES_XML_START_ELEMENT_TYPE, line_no, attr_ext + b"".join(attrs))

    def pack_end_element(line_no, tag_idx):
        return pack_node(RES_XML_END_ELEMENT_TYPE, line_no, struct.pack("<II", NO_INDEX, tag_idx))

    ns_ext = struct.pack("<II", idx_ns_prefix, idx_ns_uri)
    chunks = [
        pool_chunk,
        res_map_chunk,
        pack_node(RES_XML_START_NAMESPACE_TYPE, 1, ns_ext),
        pack_start_element(
            2,
            idx_manifest,
            [
                pack_attr(idx_ns_uri, attr_index["versionCode"], TYPE_INT_DEC, version_code),
                pack_attr(idx_ns_uri, attr_index["versionName"], TYPE_STRING, idx_version_name_val, idx_version_name_val),
                pack_attr(NO_INDEX, idx_package_attr, TYPE_STRING, idx_package_val, idx_package_val),
            ],
        ),
        pack_start_element(
            3,
            idx_uses_sdk,
            [
                pack_attr(idx_ns_uri, attr_index["minSdkVersion"], TYPE_INT_DEC, min_sdk),
                pack_attr(idx_ns_uri, attr_index["targetSdkVersion"], TYPE_INT_DEC, target_sdk),
            ],
        ),
        pack_end_element(3, idx_uses_sdk),
        pack_start_element(
            4,
            idx_application,
            [
                pack_attr(idx_ns_uri, attr_index["label"], TYPE_STRING, idx_label_val, idx_label_val),
            ],
        ),
        pack_end_element(4, idx_application),
        pack_end_element(5, idx_manifest),
        pack_node(RES_XML_END_NAMESPACE_TYPE, 5, ns_ext),
    ]
    body = b"".join(chunks)
    return _pack_chunk(RES_XML_TYPE, 8, body)


def build_minimal_dex():
    """Build a minimal 140-byte Dalvik DEX 035 binary with valid map_list, SHA-1, and Adler-32."""
    map_list = struct.pack(
        "<IHHIIHHII",
        2,
        DEX_TYPE_HEADER_ITEM, 0, 1, 0,
        DEX_TYPE_MAP_LIST, 0, 1, DEX_HEADER_SIZE,
    )
    data_size = len(map_list)
    file_size = DEX_HEADER_SIZE + data_size
    header_tail = struct.pack(
        "<20I",
        file_size,            # file_size
        DEX_HEADER_SIZE,      # header_size (0x70)
        DEX_ENDIAN_CONSTANT,  # endian_tag (0x12345678)
        0, 0,                 # link_size, link_off
        DEX_HEADER_SIZE,      # map_off
        0, 0,                 # string_ids_size, string_ids_off
        0, 0,                 # type_ids_size, type_ids_off
        0, 0,                 # proto_ids_size, proto_ids_off
        0, 0,                 # field_ids_size, field_ids_off
        0, 0,                 # method_ids_size, method_ids_off
        0, 0,                 # class_defs_size, class_defs_off
        data_size,            # data_size
        DEX_HEADER_SIZE,      # data_off
    )
    body_from_32 = header_tail + map_list
    sha1_sig = hashlib.sha1(body_from_32).digest()
    body_from_12 = sha1_sig + body_from_32
    adler = zlib.adler32(body_from_12) & 0xFFFFFFFF
    return DEX_MAGIC + struct.pack("<I", adler) + body_from_12


def build_meta_inf_manifest(entries):
    """Build a JAR/APK META-INF/MANIFEST.MF with SHA-256-Digest sections."""
    lines = [
        "Manifest-Version: 1.0",
        "Created-By: Aurora Odin3 QA Suite (offline sandbox APK fixture)",
        "",
    ]
    for name, payload in entries:
        b64 = base64.b64encode(hashlib.sha256(payload).digest()).decode("ascii")
        lines.append(f"Name: {name}")
        lines.append(f"SHA-256-Digest: {b64}")
        lines.append("")
    return ("\r\n".join(lines) + "\r\n").encode("utf-8")


def build_sandbox_apk_bytes(
    *,
    package=DEFAULT_PACKAGE,
    label=DEFAULT_LABEL,
    version_code=DEFAULT_VERSION_CODE,
    version_name=DEFAULT_VERSION_NAME,
    min_sdk=DEFAULT_MIN_SDK,
    target_sdk=DEFAULT_TARGET_SDK,
    compress=True,
):
    """Return deterministic bytes of a structurally valid minimal offline test APK."""
    manifest_xml = build_binary_manifest(
        package=package,
        label=label,
        version_code=version_code,
        version_name=version_name,
        min_sdk=min_sdk,
        target_sdk=target_sdk,
    )
    classes_dex = build_minimal_dex()
    meta_manifest = build_meta_inf_manifest(
        [("AndroidManifest.xml", manifest_xml), ("classes.dex", classes_dex)]
    )
    compression = zipfile.ZIP_DEFLATED if compress else zipfile.ZIP_STORED
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=compression) as zf:
        for arcname, payload in (
            ("AndroidManifest.xml", manifest_xml),
            ("classes.dex", classes_dex),
            ("META-INF/MANIFEST.MF", meta_manifest),
        ):
            info = zipfile.ZipInfo(filename=arcname, date_time=FIXED_ZIP_DATE_TIME)
            info.compress_type = compression
            info.external_attr = 0o644 << 16
            zf.writestr(info, payload)
    return buf.getvalue()


# ---------- Independent Structural Parsers & Verifiers ----------

def parse_axml(data):
    """Independently decode and validate a binary AXML document."""
    _require(isinstance(data, (bytes, bytearray)) and len(data) >= 8, "axml.truncated")
    root_type, root_hdr, root_size = struct.unpack_from("<HHI", data, 0)
    _require(root_type == RES_XML_TYPE and root_hdr == 8 and root_size == len(data), "axml.bad_root_header")

    pos = root_hdr
    strings = None
    resource_ids = []
    namespaces = []
    ns_stack = []
    elem_stack = []
    elements = []

    def get_str(idx):
        if idx == NO_INDEX:
            return None
        _require(strings is not None and 0 <= idx < len(strings), "axml.string_index_out_of_range")
        return strings[idx]

    while pos < len(data):
        _require(pos + 8 <= len(data), "axml.chunk_truncated")
        ctype, chdr, csize = struct.unpack_from("<HHI", data, pos)
        _require(chdr >= 8 and csize >= chdr and pos + csize <= len(data) and csize % 4 == 0,
                 "axml.chunk_bounds")
        chunk = data[pos : pos + csize]
        pos += csize

        if ctype == RES_STRING_POOL_TYPE:
            _require(strings is None and chdr == 28, "axml.bad_string_pool_header")
            str_cnt, style_cnt, flags, str_start, style_start = struct.unpack_from("<IIIII", chunk, 8)
            _require(style_cnt == 0 and style_start == 0 and flags == 0, "axml.unsupported_pool_flags")
            _require(str_start == 28 + 4 * str_cnt and str_start <= len(chunk), "axml.bad_string_pool_start")
            offsets = struct.unpack_from(f"<{str_cnt}I", chunk, 28)
            strings = []
            for off in offsets:
                abs_off = str_start + off
                _require(abs_off + 2 <= len(chunk), "axml.string_offset_oob")
                char_len = struct.unpack_from("<H", chunk, abs_off)[0]
                _require(char_len < 0x8000, "axml.long_string_unsupported")
                byte_start = abs_off + 2
                byte_end = byte_start + char_len * 2
                _require(byte_end + 2 <= len(chunk) and chunk[byte_end : byte_end + 2] == b"\x00\x00",
                         "axml.string_not_null_terminated")
                strings.append(chunk[byte_start:byte_end].decode("utf-16-le"))
        elif ctype == RES_XML_RESOURCE_MAP_TYPE:
            _require(chdr == 8 and (csize - 8) % 4 == 0, "axml.bad_resource_map")
            count = (csize - 8) // 4
            resource_ids = list(struct.unpack_from(f"<{count}I", chunk, 8))
        elif ctype == RES_XML_START_NAMESPACE_TYPE:
            _require(chdr == 16 and csize == 24, "axml.bad_start_namespace")
            prefix_idx, uri_idx = struct.unpack_from("<II", chunk, 16)
            pair = (get_str(prefix_idx), get_str(uri_idx))
            namespaces.append(pair)
            ns_stack.append(pair)
        elif ctype == RES_XML_END_NAMESPACE_TYPE:
            _require(chdr == 16 and csize == 24 and bool(ns_stack), "axml.bad_end_namespace")
            prefix_idx, uri_idx = struct.unpack_from("<II", chunk, 16)
            expected = ns_stack.pop()
            _require((get_str(prefix_idx), get_str(uri_idx)) == expected, "axml.mismatched_end_namespace")
        elif ctype == RES_XML_START_ELEMENT_TYPE:
            _require(chdr == 16 and csize >= 36, "axml.bad_start_element")
            ns_idx, name_idx, attr_start, attr_size, attr_cnt, _, _, _ = struct.unpack_from("<IIHHHHHH", chunk, 16)
            _require(attr_start == 20 and attr_size == 20 and 16 + attr_start + attr_cnt * attr_size == csize,
                     "axml.bad_attr_table")
            tag = get_str(name_idx)
            attrs = {}
            for i in range(attr_cnt):
                off = 16 + attr_start + i * attr_size
                a_ns, a_name, a_raw, val_size, val_res0, val_type, val_data = struct.unpack_from(
                    "<IIIHBBI", chunk, off
                )
                _require(val_size == 8 and val_res0 == 0, "axml.bad_res_value")
                attr_name = get_str(a_name)
                attr_ns = get_str(a_ns)
                res_id = resource_ids[a_name] if a_name < len(resource_ids) else None
                if val_type == TYPE_STRING:
                    value = get_str(val_data)
                    _require(a_raw == val_data, "axml.string_raw_mismatch")
                elif val_type == TYPE_INT_DEC:
                    value = val_data
                    _require(a_raw == NO_INDEX, "axml.int_raw_not_no_index")
                else:
                    raise ApkFixtureError(f"axml.unsupported_attr_type_{val_type}")
                key = f"{attr_ns}:{attr_name}" if attr_ns else attr_name
                attrs[key] = {"name": attr_name, "ns": attr_ns, "res_id": res_id, "value": value}
            elem_stack.append((get_str(ns_idx), tag))
            elements.append({"tag": tag, "ns": get_str(ns_idx), "attrs": attrs})
        elif ctype == RES_XML_END_ELEMENT_TYPE:
            _require(chdr == 16 and csize == 24 and bool(elem_stack), "axml.bad_end_element")
            ns_idx, name_idx = struct.unpack_from("<II", chunk, 16)
            expected = elem_stack.pop()
            _require((get_str(ns_idx), get_str(name_idx)) == expected, "axml.mismatched_end_element")
        else:
            raise ApkFixtureError(f"axml.unexpected_chunk_0x{ctype:04x}")

    _require(not elem_stack and not ns_stack and strings is not None, "axml.unclosed_tree")
    manifest_el = next((e for e in elements if e["tag"] == "manifest"), None)
    _require(manifest_el is not None and "package" in manifest_el["attrs"], "axml.missing_manifest_package")
    uses_sdk_el = next((e for e in elements if e["tag"] == "uses-sdk"), None)
    app_el = next((e for e in elements if e["tag"] == "application"), None)

    def _android_attr(el, name):
        if el is None:
            return None
        row = el["attrs"].get(f"{ANDROID_NAMESPACE_URI}:{name}")
        return None if row is None else row["value"]

    return {
        "package": manifest_el["attrs"]["package"]["value"],
        "version_code": _android_attr(manifest_el, "versionCode"),
        "version_name": _android_attr(manifest_el, "versionName"),
        "min_sdk": _android_attr(uses_sdk_el, "minSdkVersion"),
        "target_sdk": _android_attr(uses_sdk_el, "targetSdkVersion"),
        "label": _android_attr(app_el, "label"),
        "namespaces": namespaces,
        "resource_ids": resource_ids,
        "element_tags": [e["tag"] for e in elements],
    }


def verify_dex(data):
    """Independently verify Dalvik DEX 035 header, SHA-1, Adler-32, and map_list."""
    _require(isinstance(data, (bytes, bytearray)) and len(data) >= DEX_HEADER_SIZE, "dex.truncated")
    _require(data[:8] == DEX_MAGIC, "dex.bad_magic")
    stored_adler = struct.unpack_from("<I", data, 8)[0]
    actual_adler = zlib.adler32(data[12:]) & 0xFFFFFFFF
    _require(stored_adler == actual_adler, "dex.adler32_mismatch")
    stored_sha1 = bytes(data[12:32])
    actual_sha1 = hashlib.sha1(data[32:]).digest()
    _require(stored_sha1 == actual_sha1, "dex.sha1_mismatch")
    fields = struct.unpack_from("<20I", data, 32)
    file_size, header_size, endian_tag = fields[0], fields[1], fields[2]
    map_off, data_size, data_off = fields[5], fields[18], fields[19]
    _require(file_size == len(data), "dex.file_size_mismatch")
    _require(header_size == DEX_HEADER_SIZE, "dex.header_size_mismatch")
    _require(endian_tag == DEX_ENDIAN_CONSTANT, "dex.endian_mismatch")
    _require(map_off >= DEX_HEADER_SIZE and map_off + 4 <= len(data), "dex.map_off_oob")
    map_count = struct.unpack_from("<I", data, map_off)[0]
    _require(map_count >= 2 and map_off + 4 + map_count * 12 <= len(data), "dex.map_list_truncated")
    map_types = []
    for i in range(map_count):
        m_type, m_unused, m_size, m_off = struct.unpack_from("<HHII", data, map_off + 4 + i * 12)
        _require(m_unused == 0 and m_size > 0 and m_off <= len(data), "dex.bad_map_item")
        map_types.append(m_type)
    _require(DEX_TYPE_HEADER_ITEM in map_types and DEX_TYPE_MAP_LIST in map_types, "dex.missing_map_items")
    _require(data_off + data_size == file_size, "dex.data_section_mismatch")
    return {
        "version": "035",
        "file_size": file_size,
        "adler32": f"0x{actual_adler:08x}",
        "sha1": actual_sha1.hex(),
        "map_count": map_count,
    }


def verify_meta_inf_manifest(manifest_bytes, entry_map):
    """Parse META-INF/MANIFEST.MF and verify every SHA-256-Digest against actual entry bytes."""
    text = manifest_bytes.decode("utf-8")
    sections = [s for s in text.replace("\r\n", "\n").split("\n\n") if s.strip()]
    _require(len(sections) >= 2, "meta_inf.incomplete_manifest")
    main_headers = {}
    for line in sections[0].splitlines():
        key, sep, val = line.partition(": ")
        _require(bool(sep), "meta_inf.malformed_header")
        main_headers[key] = val
    _require(main_headers.get("Manifest-Version") == "1.0", "meta_inf.bad_version")
    digests = {}
    for sec in sections[1:]:
        row = {}
        for line in sec.splitlines():
            key, sep, val = line.partition(": ")
            _require(bool(sep), "meta_inf.malformed_entry")
            row[key] = val
        name = row.get("Name")
        b64_sha = row.get("SHA-256-Digest")
        _require(name and b64_sha and name in entry_map, "meta_inf.unknown_entry")
        expected = base64.b64encode(hashlib.sha256(entry_map[name]).digest()).decode("ascii")
        _require(b64_sha == expected, f"meta_inf.digest_mismatch:{name}")
        digests[name] = b64_sha
    _require("AndroidManifest.xml" in digests and "classes.dex" in digests, "meta_inf.missing_required_digests")
    return digests


def verify_apk_bytes(data):
    """Verify ZIP integrity, binary AXML manifest, DEX 035, and META-INF/MANIFEST.MF."""
    _require(isinstance(data, (bytes, bytearray)) and 0 < len(data) <= MAX_APK_READ_BYTES, "apk.invalid_size")
    try:
        with zipfile.ZipFile(io.BytesIO(data), "r") as zf:
            bad_entry = zf.testzip()
            _require(bad_entry is None, f"apk.corrupt_zip_entry:{bad_entry}")
            names = zf.namelist()
            for req in ("AndroidManifest.xml", "classes.dex", "META-INF/MANIFEST.MF"):
                _require(req in names, f"apk.missing_entry:{req}")
            entry_map = {name: zf.read(name) for name in names}
    except zipfile.BadZipFile as exc:
        raise ApkFixtureError("apk.bad_zip") from exc

    manifest = parse_axml(entry_map["AndroidManifest.xml"])
    dex = verify_dex(entry_map["classes.dex"])
    digests = verify_meta_inf_manifest(entry_map["META-INF/MANIFEST.MF"], entry_map)
    return {
        "valid_standalone_apk": True,
        "unsigned_sandbox_fixture": True,
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "entries": sorted(entry_map),
        "manifest": manifest,
        "dex": dex,
        "meta_inf_digests": digests,
    }


def verify_apk_file(path):
    """Verify an on-disk .apk file matches standalone APK + AXML + DEX + META-INF contracts."""
    p = _check_safe_path(path, is_dir=False)
    _require(p.name.lower().endswith(".apk"), "apk.bad_extension")
    _require(p.is_file(), "apk.missing_file")
    data = p.read_bytes()
    result = verify_apk_bytes(data)
    result["path"] = str(p)
    return result


# ---------- Safe Sandbox Creation & 100% Cleanup ----------

def create_sandbox_apk(
    path,
    *,
    package=DEFAULT_PACKAGE,
    label=DEFAULT_LABEL,
    version_code=DEFAULT_VERSION_CODE,
    version_name=DEFAULT_VERSION_NAME,
    min_sdk=DEFAULT_MIN_SDK,
    target_sdk=DEFAULT_TARGET_SDK,
    compress=True,
):
    """Exclusively create a verified offline sandbox APK at path (O_CREAT|O_EXCL; never overwrites)."""
    raw_path = Path(path)
    if is_forbidden_delete_path(raw_path):
        raise SafetyViolationError(
            f"FORBIDDEN_DELETE_PREFIX: refusing to create sandbox APK inside protected path '{raw_path}'"
        )
    validate_sandbox_filename(raw_path.name)
    p = _check_safe_path(raw_path, is_dir=False)
    _require(not p.exists() and not p.is_symlink(), "apk.target_already_exists")
    raw = build_sandbox_apk_bytes(
        package=package,
        label=label,
        version_code=version_code,
        version_name=version_name,
        min_sdk=min_sdk,
        target_sdk=target_sdk,
        compress=compress,
    )
    flags = (
        os.O_WRONLY | os.O_CREAT | os.O_EXCL
        | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    )
    fd = os.open(p, flags, 0o644)
    try:
        with os.fdopen(fd, "wb") as fh:
            written = fh.write(raw)
            _require(written == len(raw), "apk.short_write")
            fh.flush()
            os.fsync(fh.fileno())
    except BaseException:
        if p.exists() and not p.is_symlink():
            try:
                p.unlink()
            except OSError:
                pass
        raise
    receipt = verify_apk_file(p)
    _require(receipt["sha256"] == hashlib.sha256(raw).hexdigest(), "apk.readback_sha_mismatch")
    return receipt


def cleanup_sandbox_apk(path, *, expected_sha256=None):
    """Safely remove an agy-test-*.apk fixture and confirm 100% deletion."""
    raw_path = Path(path)
    assert_safe_delete_path(raw_path, is_dir=False, allow_host_tempdir=True)
    validate_sandbox_filename(raw_path.name)
    p = _check_safe_path(raw_path, is_dir=False)
    assert_safe_delete_path(p, is_dir=False, allow_host_tempdir=True)
    if not p.exists():
        return {"path": str(p), "removed": False, "already_absent": True}
    if expected_sha256 is not None:
        actual = hashlib.sha256(p.read_bytes()).hexdigest()
        _require(actual == expected_sha256, "apk.cleanup_sha_mismatch")
    p.unlink()
    _require(not p.exists() and not p.is_symlink(), "apk.cleanup_incomplete")
    return {"path": str(p), "removed": True, "already_absent": False}


class SandboxApkContext:
    """Context manager creating a verified agy-test-*.apk and guaranteeing 100% cleanup on exit."""

    def __init__(self, directory, *, filename=DEFAULT_FILENAME, **build_kwargs):
        self.directory = Path(directory)
        self.filename = validate_sandbox_filename(filename)
        self.build_kwargs = dict(build_kwargs)
        self.path = self.directory / self.filename
        self.receipt = None

    def __enter__(self):
        self.receipt = create_sandbox_apk(self.path, **self.build_kwargs)
        return self.receipt

    def __exit__(self, exc_type, exc, tb):
        if self.receipt is not None:
            cleanup_sandbox_apk(self.path, expected_sha256=self.receipt["sha256"])
        return False


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    sub = cli.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build", help="create an offline structurally valid agy-test-*.apk")
    b.add_argument("--out", required=True, help="absolute destination path ending in agy-test-*.apk")
    b.add_argument("--package", default=DEFAULT_PACKAGE)
    b.add_argument("--label", default=DEFAULT_LABEL)
    b.add_argument("--version-code", type=int, default=DEFAULT_VERSION_CODE)
    b.add_argument("--version-name", default=DEFAULT_VERSION_NAME)
    b.add_argument("--min-sdk", type=int, default=DEFAULT_MIN_SDK)
    b.add_argument("--target-sdk", type=int, default=DEFAULT_TARGET_SDK)
    b.add_argument("--stored", action="store_true", help="store ZIP entries uncompressed")

    v = sub.add_parser("verify", help="verify ZIP, binary AXML, DEX 035, and META-INF digests")
    v.add_argument("file")

    c = sub.add_parser("cleanup", help="safely remove an agy-test-*.apk fixture")
    c.add_argument("file")
    c.add_argument("--expected-sha256", default=None)

    a = cli.parse_args(argv)
    try:
        if a.command == "build":
            out = create_sandbox_apk(
                a.out,
                package=a.package,
                label=a.label,
                version_code=a.version_code,
                version_name=a.version_name,
                min_sdk=a.min_sdk,
                target_sdk=a.target_sdk,
                compress=not a.stored,
            )
            print(json.dumps(out, sort_keys=True))
            return 0
        if a.command == "verify":
            out = verify_apk_file(a.file)
            print(json.dumps(out, sort_keys=True))
            return 0
        if a.command == "cleanup":
            out = cleanup_sandbox_apk(a.file, expected_sha256=a.expected_sha256)
            print(json.dumps(out, sort_keys=True))
            return 0
        raise ApkFixtureError("unknown command")
    except (ApkFixtureError, OSError, ValueError) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
