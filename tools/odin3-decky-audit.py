#!/usr/bin/env python3
"""Offline, non-executing audit of Decky frontend bundles (Python 3.9+).

Print structural evidence only. Never import, evaluate, or fetch a bundle.
Manual first-screen inferences apply only to the exact reviewed bytes.
"""

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

# sha256 -> (manifest name, local RPC count, initial read candidates,
# initial calls requiring special care, optional preview). No permissions.
REVIEWS = {
    "39fd7e81557fc23b81fac5fdf123109952796e085da9a076087964d91ded30f1": (
        "Armada Control", 51,
        "get_initial_config get_installed_games get_compat_applied get_device_config "
        "get_controller_config get_profiles_config get_experimental_config get_about_config "
        "get_fans_state get_sleep_logs_status", "", "",
    ),
    "ee337d6054bc4cb627fd3cfc6e26fdd341d273af8234207aa2851b3801485f58": (
        "Armada Emulation", 16, "get_catalog get_status", "check_updates", "",
    ),
    "ef45c892a5d4c9338f5c38689389467f28e69c4be1dfc2264027abbe4e2d63b0": (
        "Armada Store", 19, "get_catalog get_status", "check_updates", "",
    ),
    "70c263f6bef5fc14ccef5b4c5012352f03ae33e8266933de631e9d7ca7891467": (
        "Wine Cellar", 0, "", "", "",
    ),
    "7c996db2d27d25bc089192d8114274b2e2189e7a18367c71ae9e9db66bdafb01": (
        "Decky Clash ARM64", 32, "get_version get_config get_subscription_list get_dashboard_list get_ip",
        "check_update", "",
    ),
    "4e4e29b1a30d0302e8d011577a8e6abb48d5d09f050ab444408fa5b6efc25e35": (
        "LSFG-VK + SGSR", 14, "", "get_panel_state", "",
    ),
    "d715ea68304c41ad2ce7d584c48debead01c548bd57cb61930c3a8df66490b38": (
        "Odin3 NPU Power", 3, "get_npu_status", "", "",
    ),
    "cc011dff52c9476158b2cd800b807477e27abfdc9ba440778ff92c470ab3373e": (
        "Tech Collections", 1, "", "", "dataset",
    ),
    "f42b050131dff1e9a0525c6cba7f37a15c851ffc714c9c0b6ba12cd2372b2c75": (
        "Vela", 28, "get_settings", "update_state", "npu_update_status check_npu_update",
    ),
}
# Conditional effects identified by reading the matching call sites. They
# can happen without a button press. See the document for prerequisites.
PENDING = "record_shortcut clear_shortcut clear_reload restart_decky"
AUTOMATIC = {
    "Armada Control": "save_compat_applied set_companion_locked",
    "Armada Emulation": PENDING,
    "Armada Store": PENDING,
    "Decky Clash ARM64": "update_all_subscriptions restart_core set_external_status",
    "LSFG-VK + SGSR": "update_settings",
    "Vela": "llfg_off launch_fix window_fix apply_model apply_npu_fg apply_npu_sr",
}
INIT = "__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit"
STEAM = set("""
    SteamClient App LocalizationManager Router SteamUIStore SystemPowerStore
    SuspendResumeStore appDetailsStore appStore downloadsStore securitystore
    settingsStore collectionStore loginStore
""".split())
RUNTIME = set("SP_REACT SP_JSX DeckyPluginLoader DeckyBackend".split())
LIFECYCLE = set("alwaysRender onDismount setInterval clearInterval setTimeout clearTimeout".split())
IO = set("WebSocket fetch localStorage".split())
MAX_SIZE = 8 * 1024 * 1024

# Target emitted JS forms, skipping comments and literal text, while retaining
# expressions in template strings. This is not a general JS parser.
TOKEN = re.compile(
    r"""(?P<skip>\s+|//[^\n]*|/\*.*?\*/)|"""
    r"""(?P<string>"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*')|"""
    r"""[\w$]+|\?\.|=>|.""", re.S
)
TEMPLATE = re.compile(r"\\.|[^\\`$]+|\$\{|.", re.S)
REGEX = re.compile(r"/(?:\\[^\n]|\[(?:\\[^\n]|[^\]\\\n])*\]|[^/\\\n\[])+/[a-z]*")
IDENT = re.compile(r"[A-Za-z_$][\w$]*", re.ASCII)
LABEL = re.compile(r"[a-zA-Z0-9_][a-zA-Z0-9_. +\-]{0,79}")
SYMBOL = re.compile(r"[a-zA-Z_][a-zA-Z0-9_]*")
ROUTE = re.compile(r"/?[a-zA-Z0-9_/-]{1,96}")


def tokenize(source):
    words, lines = [], []
    pos, line = 0, 1
    templates = []  # 0 = literal text, positive = expression brace depth
    while pos < len(source):
        literal = templates and not templates[-1]
        match = (TEMPLATE if literal else TOKEN).match(source, pos)
        if not literal and match[0] == "/" and words and words[-1] in (
            "=", "(", ",", "[", ":", "!", "return", "=>", "?"
        ):
            match = REGEX.match(source, pos) or match
        value = match[0]
        if literal:
            if value == "`":
                templates.pop()
            elif value == "${":
                templates[-1] = 1
        elif match.lastgroup != "skip":
            if value == "`":
                templates.append(0)
            elif templates and value in ("{", "}"):
                templates[-1] += 1 if value == "{" else -1
            if value in ("'", '"') or (value == "/" and source.startswith("/*", pos)):
                raise ValueError("unterminated literal or comment")
            words.append("." if value == "?." else value)
            lines.append(line)
        line += value.count("\n")
        pos = match.end()
    if templates:
        raise ValueError("unterminated template")
    return words, lines


def string(token, pattern):
    if token[:1] in ("'", '"') and pattern.fullmatch(token[1:-1]):
        return token[1:-1]
    return None


def audit(raw):
    digest = hashlib.sha256(raw).hexdigest()
    words, lines = tokenize(raw.decode("utf-8-sig").replace("\r\n", "\n"))
    words.extend([""] * 12)  # bounded lookahead and empty left sentinel
    name = None
    constants, apis, aliases, alias_owners = {}, {}, {}, {}
    initializers, backends = set(), set()
    connections = []
    wrapper_body = None
    evidence = {key: {} for key in (
        "api", "dfl", "steam", "runtime", "routes", "events", "lifecycle", "io",
        "rpc", "cross_plugin", "loader_routes", "unresolved",
    )}

    def record(group, key):
        evidence[group].setdefault(key, line)

    for i, line in enumerate(lines):
        word = words[i]
        if word == "manifest" and words[i + 1 : i + 3] == ["=", "{"]:
            if words[i + 3] in ('"name"', "'name'", "name") and words[i + 4] == ":":
                name = string(words[i + 5], LABEL)
        if word == "const" and words[i + 2] == "=":
            key, value = words[i + 1], words[i + 3]
            constants[key] = string(value, LABEL) or (value if value in ("1", "2") else None)
            if words[i + 3 : i + 6] == ["window", ".", INIT]:
                initializers.add(key)
            if words[i + 3 : i + 6] == ["window", ".", "DeckyBackend"]:
                backends.add(key)
            if value in apis and words[i + 4] == ".":
                aliases[key] = words[i + 5]
                alias_owners[key] = apis[value]
        if word in initializers and words[i + 1 : i + 4] == [".", "connect", "("]:
            v = constants.get(words[i + 4], words[i + 4])
            target = name if words[i + 6 : i + 9] == ["manifest", ".", "name"] else (
                string(words[i + 6], LABEL) or constants.get(words[i + 6])
            )
            connections.append({"line": line, "version": int(v) if v in ("1", "2") else None,
                                "target": target})
            if words[i - 1] == "=":
                apis[words[i - 2]] = target

        # Keep member paths and their first line, never call arguments or URLs.
        if word in STEAM or word in RUNTIME or word in ("DFL", "RequestType", "TaskType"):
            path = word
            j = i + 1
            while words[j] == "." and IDENT.fullmatch(words[j + 1]):
                path += "." + words[j + 1]
                j += 2
            if word == "DFL":
                record("dfl", path)
            elif word in RUNTIME:
                record("runtime", path)
            elif word in STEAM:
                if word != "Router" or words[i - 2] != "DFL":
                    record("steam", path)
            else:
                record("io", path)
        if word in LIFECYCLE:
            record("lifecycle", word)
        if word == "toaster" and words[i + 1 : i + 3] == [".", "toast"]:
            record("runtime", "toaster.toast")
        if word in IO:
            record("io", word)
            if word == "WebSocket" and words[i - 1] == "new":
                record("io", "new WebSocket")
        if word == "progressEvent" and words[i + 1] == ":":
            record("events", "progressEvent " + (string(words[i + 2], SYMBOL) or "?"))
        if word == "route" and words[i + 1] == ":":
            route = string(words[i + 2], ROUTE)
            if route and route.startswith("/"):
                record("routes", "page " + route + ("*" if words[i + 3] == "+" else ""))
        if word in ("addRoute", "removeRoute", "Navigate") and words[i + 1] == "(":
            if aliases.get(words[i - 2]) == "routerHook" or words[i - 2] in ("Router", "Navigation"):
                target = string(words[i + 2], ROUTE) if words[i + 3] in (",", ")") else None
                record("routes", word + " " + (target or "?"))

        # Resolve API aliases, direct api.call (including LSFG's second
        # connection) and Vela's local wrap(name) -> callable(name) factory.
        if word in apis and words[i + 1] == "." and IDENT.fullmatch(words[i + 2]):
            record("api", words[i + 2])
        if words[i + 1] != "(":
            continue
        member = words[i - 1] == "."
        receiver = words[i - 2]
        if member and receiver in backends and word == "call":
            route = string(words[i + 2], ROUTE) if words[i + 3] in (",", ")") else None
            record("loader_routes", route or "?")
            continue
        if word == "wrap" and words[i - 1] == "function":
            if (aliases.get("callable") == "callable" and words[i + 2 : i + 12] ==
                    ["name", ")", "{", "const", "fn", "=", "callable", "(", "name", ")"]):
                aliases["wrap"] = "wrapper"
                alias_owners["wrap"] = alias_owners["callable"]
                wrapper_body = i + 8
            continue
        if member:
            method = word if receiver in apis else None
        else:
            method = aliases.get(word)
        arg = words[i + 2]
        if method in ("addEventListener", "removeEventListener"):
            event = string(arg, SYMBOL) if words[i + 3] == "," else None
            record("events", method + " " + (event or "?"))
        if method not in ("call", "callable", "wrapper"):
            continue
        if method == "callable" and i == wrapper_body:
            continue
        rpc = string(arg, SYMBOL) if words[i + 3] in (",", ")") else None
        owner = apis[receiver] if member else alias_owners.get(word, name)
        if not rpc or not owner:
            record("unresolved", f"{method}@{line}")
        elif owner == name:
            record("rpc", rpc)
        else:
            record("cross_plugin", owner + "." + rpc)

    review = REVIEWS.get(digest)
    inference = None
    if review and name == review[0]:
        reads, caution, preview = [sorted(group.split()) for group in review[2:]]
        automatic = sorted(AUTOMATIC.get(name, "").split())
        inferred = set(reads + caution + preview + automatic)
        if len(evidence["rpc"]) != review[1] or not inferred.issubset(evidence["rpc"]):
            raise ValueError("reviewed RPC missing from static extraction")
        inference = {
            "startup_read_candidates": reads, "startup_caution": caution,
            "optional_preview": preview, "conditional_effects": automatic,
            "other_rpc_needs_review": sorted(set(evidence["rpc"]) - inferred),
        }
    return {"name": name, "sha256": digest, "connect": connections,
            "first_line": evidence, "inference": inference}


def scan(directory, verify_nine=False):
    files = sorted(directory.glob("*.js"), key=lambda path: (path.name.casefold(), path.name))
    if not files:
        raise ValueError("no .js samples")
    reports = []
    for path in files:
        if path.is_symlink() or not path.is_file() or path.stat().st_size > MAX_SIZE:
            raise ValueError("expected regular .js files up to 8 MiB")
        reports.append(audit(path.read_bytes()))
    if verify_nine:
        if len(reports) != len(REVIEWS) or {r["sha256"] for r in reports} != set(REVIEWS):
            raise ValueError("sample set changed; review before reusing fixtures")
        for r in reports:
            versions = [c["version"] for c in r["connect"] if c["target"] == r["name"]]
            if versions != [2, 1] or not r["inference"] or r["first_line"]["unresolved"]:
                raise ValueError("incomplete extraction for reviewed sample")
    return {"schema": 1, "mode": "static", "plugins": reports}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="local directory of .js samples, non-recursive")
    parser.add_argument("--verify-nine", action="store_true", help="require the nine reviewed bundles")
    args = parser.parse_args()
    try:
        result = scan(args.directory, args.verify_nine)
    except UnicodeDecodeError:
        parser.error("expected UTF-8 JavaScript")
    except OSError:
        parser.error("cannot read local samples")
    except ValueError as error:
        parser.error(str(error))
    json.dump(result, sys.stdout, indent=2, sort_keys=True)
    print()


if __name__ == "__main__":
    main()
