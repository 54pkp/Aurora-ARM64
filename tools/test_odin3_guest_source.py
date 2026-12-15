"""Pure fixture builds, with no Git, Cargo, network, real libraries or services."""
import hashlib
import json
import io
from types import SimpleNamespace
import sys
import os
from pathlib import Path
import runpy
import struct
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
source = runpy.run_path(str(HERE / "odin3-guest-source.py"))
REV = "a" * 40
X86, X64 = source["TARGETS"]


def pe(bits):
    data = bytearray(1024)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 64)
    cpu, kind, opt = (0x14c, 0x10b, 224) if bits == 32 else (0x8664, 0x20b, 240)
    struct.pack_into("<4sHH12xHHH", data, 64, b"PE\0\0", cpu, 1, opt, 0x2002, kind)
    struct.pack_into("<II12xI", data, 88 + opt + 16, 512, 512, 0x60000020)
    return bytes(data)


class FakeBuild:
    def __init__(self):
        self.sources = {"Cargo.toml": b"workspace", "Cargo.lock": b"lock",
                        "crates/steamclient/Cargo.toml": b"package",
                        "crates/steamclient/src/lib.rs": b"example\r\n"}
        self.commands = []
        self.blobs = {}

    def __call__(self, program, args, data=None):
        self.commands.append((program, args))
        if program == "cargo":
            return self.compile(args)
        assert program == "git"
        if args == ["cat-file", "-t", REV]:
            return b"commit\n"
        if args[:2] == ["ls-tree", "--full-tree"]:
            inputs = [*source["INPUTS"]]
            if isinstance(self, FakeTests):
                inputs.append(source["PROBE"])
            assert args == ["ls-tree", "--full-tree", "-rlz", REV, "--", *inputs]
            listing = bytearray()
            for name, payload in self.sources.items():
                size = len(payload)
                oid = hashlib.sha1(b"blob %d\0" % size + payload).hexdigest().encode()
                self.blobs[oid] = b"%s blob %d\n" % (oid, size) + payload + b"\n"
                listing.extend(b"100644 blob %s %d\t%s\0" % (oid, size, name.encode()))
            return bytes(listing)
        assert args == ["cat-file", "--batch"]
        return b"".join(self.blobs[key] for key in data.splitlines())

    def compile(self, args):
        tree = Path(args[args.index("--manifest-path") + 1]).parent
        out = Path(args[args.index("--target-dir") + 1])
        assert not out.exists()
        crate = tree / "crates/steamclient"
        messages = []
        for bits, triple in ((32, "i686-pc-windows-msvc"), (64, "x86_64-pc-windows-msvc")):
            dll = out / triple / "release/steamclient.dll"
            dll.parent.mkdir(parents=True)
            dll.write_bytes(pe(bits))
            messages.append(dict(reason="compiler-artifact", fresh=False, executable=None,
                package_id="path+" + crate.as_uri() + "#1.0.0-rc7", manifest_path=str(crate/"Cargo.toml"),
                target=dict(name="steamclient", kind=["cdylib", "rlib"], crate_types=["cdylib", "rlib"],
                            src_path=str(crate/"src/lib.rs")),
                profile=dict(test=False, opt_level="3"), features=["odin-standalone"], filenames=[str(dll)]))
        messages.append(dict(reason="build-finished", success=True))
        self.alter(messages)
        return b"".join(json.dumps(row).encode() + b"\n" for row in messages)

    def alter(self, messages):
        pass


def exe_image(bits, tag):
    # Header-only fixture. No executable code or external PE files.
    data = bytearray(pe(bits))
    struct.pack_into("<H", data, 86, 2)
    return bytes(data) + tag


class FakeTests(FakeBuild):
    def __init__(self, fault=None):
        super().__init__()
        self.fault = fault
        if fault != "no-probe":
            self.sources[source["PROBE"]] = b"reviewed fixture, never compiled"

    def __call__(self, program, args, data=None):
        if program == "git" or (program == "cargo" and args[0] == "build"):
            return super().__call__(program, args, data)
        self.commands.append((program, args))
        if program == "cargo":
            assert args[:2] == ["test", "--no-run"]
            original = self.commands[-2][1]
            assert original[0] == "build" and args[2:] == original[1:]
            tree = Path(args[args.index("--manifest-path") + 1]).parent
            out = Path(args[args.index("--target-dir") + 1])
            crate = tree / "crates/steamclient"
            rows = []
            for bits, target in zip((32, 64), source["TARGETS"].values()):
                exe = out / target / "release/deps/steamclient-1234567890abcdef.exe"
                exe.parent.mkdir()
                exe.write_bytes(exe_image(32 if self.fault == "width" else bits, b"unit"))
                rows.append(dict(reason="compiler-artifact", executable=str(exe), filenames=[str(exe)],
                    fresh=False, features=["odin-standalone"], manifest_path=str(crate / "Cargo.toml"),
                    package_id="path+" + crate.as_uri() + "#1.0.0-rc7",
                    profile=dict(test=True, opt_level="3"),
                    target=dict(name="steamclient", test=True, kind=["cdylib", "rlib"],
                                crate_types=["cdylib", "rlib"], src_path=str(crate / "src/lib.rs"))))
            if self.fault == "stale":
                rows[1]["fresh"] = True
            if self.fault == "feature":
                rows[1]["features"] = []
            if self.fault == "duplicate":
                rows[1] = rows[0]
            if self.fault == "partial":
                rows.pop()
            return b"\n".join(json.dumps(row).encode() for row in rows + [dict(reason="build-finished", success=True)])
        if program == "unit":
            assert args[1:] == ["--exact", *source["CASES"], "--format", "pretty", "--color", "never",
                                "--test-threads=1"]
            names = list(source["CASES"])
            if self.fault == "lost":
                names.pop()
            if self.fault == "replayed":
                names[-1] = names[0]
            if self.fault == "unit-changed":
                Path(args[0]).write_bytes(Path(args[0]).read_bytes() + b"changed")
            rows = [f"test {case} ... ok" for case in names]
            count = len(rows)
            if self.fault == "ignored":
                rows[0] = rows[0].replace("ok", "ignored")
            return "\r\n".join([f"running {count} tests", *rows,
                f"test result: ok. {count} passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.01s"]).encode()
        if program == "rustc":
            exe = Path(args[args.index("-o") + 1])
            assert data == self.sources[source["PROBE"]]
            bits = 32 if args[args.index("--target") + 1].startswith("i686") else 64
            assert exe.name == f"probe{bits}.exe"
            exe.write_bytes(exe_image(bits, b"probe"))
            return b""
        assert program == "smoke" and len(args) == 1
        exe = Path(args[0])
        bits = 32 if exe.name == "probe32.exe" else 64
        guest = exe.parent.parent / "pair" / f"steamclient{bits}.dll"
        assert guest.read_bytes() == pe(bits)
        if bits == 64:
            if self.fault == "marker":
                return b"aurora-no-ipc-v1 32\n"
            if self.fault == "changed":
                guest.write_bytes(pe(bits) + b"x")
            if self.fault == "error":
                raise source["subprocess"].CalledProcessError(1, "private")
        return f"aurora-no-ipc-v1 {bits}\r\n".encode()


class Build(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.out = self.root / "out"
        self.fake = FakeBuild()
        guard = patch.object(source["subprocess"], "run", side_effect=AssertionError("external command"))
        guard.start()
        self.addCleanup(guard.stop)

    def test_opt_in_links_exact_tests_and_both_no_ipc_results_to_published_files(self):
        fake = FakeTests()
        report = source["build"](REV, self.out, fake, test_pair=True)
        local = report["local_tests"]
        self.assertEqual(report["runtime"], "unverified")
        self.assertEqual([p for p, _ in fake.commands[-7:]], ["cargo", "unit", "rustc", "smoke",
                                                               "unit", "rustc", "smoke"])
        self.assertEqual(set(local["results"]), {X86, X64})
        self.assertEqual(set(p.name for p in self.out.iterdir()), {X86, X64, "source.json"})
        for bits, name in ((32, X86), (64, X64)):
            row = local["results"][name]
            self.assertEqual(row["dll_sha256"], report["files"][name])
            self.assertEqual(row["no_ipc"], "passed")
            self.assertEqual(row["unit_sha256"], hashlib.sha256(exe_image(bits, b"unit")).hexdigest())
            self.assertEqual(row["probe_sha256"], hashlib.sha256(exe_image(bits, b"probe")).hexdigest())

    def test_incomplete_or_changed_offline_batch_never_publishes(self):
        checks = {"no-probe": "missing offline probe", "partial": "incomplete Cargo batch", "duplicate": "wrong or repeated test target",
                  "stale": "wrong Cargo unit", "feature": "wrong Cargo unit", "width": "wrong test image",
                  "ignored": "incomplete guest tests", "lost": "incomplete guest tests",
                  "replayed": "incomplete guest tests", "unit-changed": "unit changed",
                  "marker": "missing smoke marker", "changed": "guest digest mismatch", "error": "private"}
        for fault, reason in checks.items():
            with self.subTest(fault=fault):
                exc = source["subprocess"].CalledProcessError if fault == "error" else ValueError
                with self.assertRaisesRegex(exc, reason):
                    source["build"](REV, self.out, FakeTests(fault), test_pair=True)
                self.assertEqual(list(self.root.iterdir()), [])

    def test_pair_cli_runs_only_private_targets_with_sanitized_environment(self):
        tools, cache = self.root / "local", self.root / "cache"
        tools.mkdir()
        cache.mkdir()
        for name in ("git.exe", "cargo.exe", "rustc.exe"):
            (tools / name).write_bytes(b"never run")
        opts = ["--git", str(tools / "git.exe"), "--toolchain-bin", str(tools), "--cargo-home", str(cache),
                "--revision", REV, "--out", str(self.out), "--test-pair"]
        injected = dict(PATH="private", STEAMINRUST_IPC="private", STEAMINRUST_STEAMCLIENT_LOG="private",
                        SteamAppId="private", SYSTEMROOT="system")
        windows = SimpleNamespace(**vars(os))
        windows.name, windows.environ = "nt", injected
        fake = FakeTests()

        def launch(command, **kwargs):
            exe = Path(command[0])
            self.assertIs(kwargs["check"], True)
            if exe.parent == tools:
                program, args = exe.stem, command[1:]
            else:
                self.assertEqual(kwargs["env"], {"SYSTEMROOT": "system"})
                self.assertEqual(kwargs["cwd"], exe.parent)
                self.assertEqual(kwargs["timeout"], 60)
                self.assertIn(self.root, exe.parents)
                program, args = ("unit" if exe.name.startswith("steamclient-") else "smoke"), command
                if exe.name == "probe64.exe":
                    raise source["subprocess"].TimeoutExpired("private", 60)
            return SimpleNamespace(stdout=fake(program, args, kwargs["input"]))

        exists = os.path.lexists
        def isolated(path):
            return False if Path(path).name in ("config", "config.toml") else exists(path)
        with patch.dict(source["main"].__globals__, HERE=self.root / "repo/tools", os=windows), \
                patch.object(source["subprocess"], "run", side_effect=launch), \
                patch.object(os.path, "lexists", side_effect=isolated), \
                patch.object(sys, "stdout", io.StringIO()) as stdout, \
                patch.object(sys, "stderr", io.StringIO()) as stderr:
            self.assertEqual(source["main"](opts), 1)
        self.assertFalse(self.out.exists())
        self.assertEqual(stdout.getvalue(), "")
        self.assertEqual(stderr.getvalue(), "Guest build failed at x86_64-pc-windows-msvc standalone DLL smoke\n")

    def test_local_evidence_pins_the_attempt_even_when_dll_bytes_repeat(self):
        first, second = [source["build"](REV, self.root / name, FakeTests(), test_pair=True)
                         for name in ("first", "second")]
        self.assertEqual(first["files"], second["files"])
        self.assertEqual(first["build_sha256"], second["build_sha256"])
        self.assertNotEqual(first["local_tests_sha256"], second["local_tests_sha256"])
        for report in (first, second):
            local = report["local_tests"]
            self.assertEqual(local["source_sha256"], report["source_sha256"])
            self.assertEqual(local["build_sha256"], report["build_sha256"])
            digest = hashlib.sha256(source["PAIR"]["canonical"](local)).hexdigest()
            self.assertEqual(report["local_tests_sha256"], digest)

    def test_commit_blobs_not_checkout(self):
        tree = self.root / "src"
        source["materialize"](REV, tree, self.fake)
        for name, raw in self.fake.sources.items():
            self.assertEqual((tree / name).read_bytes(), raw)

    def test_refuse_unsafe_tree_or_replaced_object(self):
        for name in ("apps/../bad", "crates/a.dll", "apps/.cargo/config", "apps/C:drive"):
            fake = FakeBuild()
            fake.sources[name] = b"x"
            with self.subTest(name=name), self.assertRaises(ValueError):
                source["materialize"](REV, self.root / "bad", fake)

        def corrupt(*args):
            return self.fake(*args).replace(b"example", b"altered")
        with self.assertRaisesRegex(ValueError, "source object mismatch"):
            source["materialize"](REV, self.root / "src", corrupt)

    def test_one_locked_offline_build_with_both_targets(self):
        paths = source["compile_pair"](self.root / "source", self.out, self.fake)
        self.assertEqual(paths.keys(), {X86, X64})
        [(program, args)] = self.fake.commands
        self.assertEqual(program, "cargo")
        self.assertEqual([args[i+1] for i, item in enumerate(args) if item == "--target"],
                         ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"])
        for arg in ("--locked", "--offline", "--release", "--lib", "--no-default-features"):
            self.assertIn(arg, args)
        self.assertEqual(args[args.index("--features")+1], "odin-standalone")
        with self.assertRaisesRegex(ValueError, "existing Cargo outputs"):
            source["compile_pair"](self.root / "source", self.out, self.fake)

    def test_reject_stale_wrong_or_partial_cargo_events(self):
        for i, alter in enumerate([
            lambda m: m.pop(0), lambda m: m.pop(), lambda m: m.append(m[0]),
            lambda m: m.insert(1, m[0]), lambda m: m[-1].update(success=1),
            lambda m: m[1].update(features=[]), lambda m: m[0].update(fresh=True),
            lambda m: m[0].update(package_id="unrelated"), lambda m: m[0].update(manifest_path="other"),
            lambda m: m[1]["target"].update(kind=["bin"]), lambda m: m[1]["profile"].update(test=True),
            lambda m: m[0]["filenames"].append("other.dll"), lambda m: m[1].update(filenames=m[0]["filenames"]),
        ]):
            self.fake.alter = alter
            with self.subTest(i=i), self.assertRaises(ValueError):
                source["compile_pair"](self.root / "source", self.root / str(i), self.fake)

    def test_publish_only_pair_accepted_by_existing_preflight(self):
        receipt = source["build"](REV, self.out, self.fake)
        self.assertEqual({p.name for p in self.out.iterdir()}, {X86, X64, "source.json"})
        raw = (self.out / "source.json").read_bytes()
        self.assertEqual(hashlib.sha256(raw).hexdigest(), receipt["source_sha256"])
        rows = json.loads(raw)["files"]
        self.assertEqual(rows[X86]["build_id"], rows[X64]["build_id"])
        self.assertEqual(receipt["build_id"], rows[X86]["build_id"])
        self.assertEqual(receipt["runtime"], "unverified")
        self.assertNotIn("local_tests", receipt)
        self.assertEqual([exe for exe, _ in self.fake.commands], ["git", "git", "git", "cargo"])
        self.assertEqual(receipt["files"][X86], hashlib.sha256(pe(32)).hexdigest())
        self.assertEqual(receipt["files"][X64], hashlib.sha256(pe(64)).hexdigest())
        self.assertFalse((self.out / "acceptance.json").exists())
        with self.assertRaisesRegex(ValueError, "output exists"):
            source["build"](REV, self.out, self.fake)
        self.assertEqual((self.out / "source.json").read_bytes(), raw)

    def test_failure_during_second_image_never_publishes_a_pair(self):
        for op in ("bad-image", "extra", "reported-failure", "lost-image"):
            def alter(messages):
                dll = Path(messages[1]["filenames"][0])
                if op == "bad-image":
                    dll.write_bytes(pe(32))
                elif op == "extra":
                    (dll.parent / "extra.DLL").write_bytes(b"x")
                elif op == "lost-image":
                    dll.unlink()
                else:
                    messages[-1]["success"] = False
            self.fake.alter = alter
            with self.subTest(op=op), self.assertRaises((OSError, ValueError)):
                source["build"](REV, self.out, self.fake)
            self.assertFalse(list(self.root.iterdir()))

    def test_private_checkout_changes_discard_everything(self):
        for mode in ("add", "modify", "remove"):
            def alter(messages):
                src = Path(messages[0]["target"]["src_path"])
                if mode == "add":
                    src.with_name("untracked.rs").write_bytes(b"x")
                elif mode == "modify":
                    src.write_bytes(b"changed\r\n")
                else:
                    src.unlink()
            self.fake.alter = alter
            with self.subTest(mode=mode), self.assertRaises(ValueError):
                source["build"](REV, self.out, self.fake)
            self.assertFalse(self.out.exists())

    def test_distinct_attempts_never_share_batch_or_cargo_directory(self):
        reports = [source["build"](REV, self.root / name, self.fake) for name in ("a", "b")]
        self.assertNotEqual(reports[0]["build_id"], reports[1]["build_id"])
        self.assertNotEqual(reports[0]["source_sha256"], reports[1]["source_sha256"])
        self.assertEqual(reports[0]["files"], reports[1]["files"])
        targets = [args[args.index("--target-dir") + 1] for exe, args in self.fake.commands if exe == "cargo"]
        self.assertEqual(len(set(targets)), 2)

    def test_controlled_process_boundary_with_fake_tools(self):
        suffix = ".exe" if os.name == "nt" else ""
        toolchain = self.root / "tools"
        cache = self.root / "cache"
        toolchain.mkdir()
        cache.mkdir()
        git = toolchain / ("git" + suffix)
        cargo = toolchain / ("cargo" + suffix)
        rustc = toolchain / ("rustc" + suffix)
        for path in (git, cargo, rustc):
            path.write_bytes(b"never run")
        env = {"RUSTC_WRAPPER": "foreign", "GIT_DIR": "foreign", "CARGO_TARGET_DIR": "foreign",
               "RUSTFLAGS": "foreign", "CARGO_PROFILE_RELEASE_OPT_LEVEL": "foreign"}
        run = source["runner"](git, toolchain, cache, env)

        def fake_run(command, **kwargs):
            exe, *args = command
            self.assertTrue(kwargs["check"])
            self.assertFalse(set(env).intersection(kwargs["env"]))
            if exe == str(git):
                self.assertEqual(kwargs["env"]["GIT_ALLOW_PROTOCOL"], "")
                self.assertEqual(kwargs["env"]["GIT_NO_REPLACE_OBJECTS"], "1")
                return SimpleNamespace(stdout=self.fake("git", args, kwargs["input"]))
            self.assertEqual(exe, str(cargo))
            self.assertEqual(kwargs["env"]["RUSTC"], str(rustc))
            self.assertEqual(kwargs["env"]["CARGO_NET_OFFLINE"], "true")
            self.assertEqual(kwargs["cwd"] / "Cargo.toml", Path(args[args.index("--manifest-path")+1]))
            return SimpleNamespace(stdout=self.fake("cargo", args))

        with patch.object(source["subprocess"], "run", side_effect=fake_run):
            # Never inspect an ambient Cargo config in this synthetic test.
            exists = os.path.lexists
            def isolated(path):
                return False if Path(path).name in ("config", "config.toml") else exists(path)
            with patch.object(os.path, "lexists", side_effect=isolated):
                report = source["build"](REV, self.out, run)
        self.assertEqual(report["revision"], REV)

    def test_unsuccessful_builder_never_prints_a_pin(self):
        opts = ["--git", str(self.root / "git"), "--toolchain-bin", str(self.root / "bin"),
                "--cargo-home", str(self.root / "cache"), "--revision", REV, "--out", str(self.out)]
        def fail(program, args, data=None):
            raw = self.fake(program, args, data)
            if program == "cargo":
                raise source["subprocess"].CalledProcessError(1, "private", output=raw)
            return raw
        with patch.dict(source["main"].__globals__, HERE=self.root/"repo/tools", runner=lambda *a: fail), \
                patch.object(sys, "stdout", io.StringIO()) as stdout, \
                patch.object(sys, "stderr", io.StringIO()) as stderr:
            self.assertEqual(source["main"](opts), 1)
        self.assertFalse(self.out.exists())
        self.assertEqual(stdout.getvalue(), "")
        self.assertIn("locked offline Cargo build", stderr.getvalue())
        self.assertNotIn("private", stderr.getvalue())
        self.assertTrue(any(tool == "cargo" for tool, _ in self.fake.commands))


    def test_only_private_cargo_alias_is_accepted(self):
        deps = self.root / "deps"
        deps.mkdir()
        src = self.root / "steamclient.dll"
        src.write_bytes(pe(32))
        alias = deps / "steamclient.dll"
        alias.write_bytes(pe(32))
        dest = self.root / "staged"
        attrs = src.lstat()
        linked = SimpleNamespace(st_dev=attrs.st_dev, st_ino=attrs.st_ino, st_mode=attrs.st_mode,
                                 st_size=attrs.st_size, st_nlink=2)
        observed = {src: linked}

        def fake_stat(path):
            return observed[path] if path in observed else source["plain"](path)

        stage = source["stage_dll"]
        with patch.dict(stage.__globals__, plain=fake_stat):
            with self.assertRaisesRegex(ValueError, "unrelated DLL link"):
                stage(src, dest, 32)
            observed[alias] = linked
            self.assertEqual(stage(src, dest, 32), hashlib.sha256(pe(32)).hexdigest())
        self.assertEqual(dest.lstat().st_nlink, 1)
        self.assertFalse(os.path.samestat(attrs, dest.lstat()))

    def test_final_preflight_veto_and_late_destination(self):
        with patch.dict(source["PAIR"], verify=unittest.mock.Mock(side_effect=ValueError("veto"))):
            with self.assertRaisesRegex(ValueError, "veto"):
                source["build"](REV, self.out, self.fake)
        self.assertFalse(list(self.root.iterdir()))
        self.fake.alter = lambda messages: self.out.mkdir()
        with self.assertRaisesRegex(ValueError, "appeared"):
            source["build"](REV, self.out, self.fake)
        self.assertEqual(list(self.out.iterdir()), [])

    def test_cli_rejects_wrong_second_target_with_only_a_stage_label(self):
        def alter(messages):
            Path(messages[1]["filenames"][0]).write_bytes(pe(32))
        self.fake.alter = alter
        opts = ["--git", str(self.root / "git"), "--toolchain-bin", str(self.root / "bin"),
                "--cargo-home", str(self.root / "cache"), "--revision", REV, "--out", str(self.out)]
        with patch.dict(source["main"].__globals__, HERE=self.root/"repo/tools", runner=lambda *a: self.fake), \
                patch.object(sys, "stdout", io.StringIO()) as stdout, \
                patch.object(sys, "stderr", io.StringIO()) as stderr:
            self.assertEqual(source["main"](opts), 1)
        self.assertFalse(list(self.root.iterdir()))
        self.assertEqual(stdout.getvalue(), "")
        self.assertEqual(stderr.getvalue(), "Guest build failed at x86_64-pc-windows-msvc image\n")

    def test_cli_publishes_guest_pins_only_with_dependency_noise(self):
        def alter(messages):
            for row in messages[:2]:
                dll = Path(row["filenames"][0])
                row["filenames"].extend([str(dll) + ".lib", str(dll.with_suffix(".rlib"))])
            messages[:0] = [
                dict(reason="compiler-artifact", target=dict(name="derive"),
                     filenames=[str(self.root / "deps/derive.dll")]),
                dict(reason="compiler-message", message=dict(message="private diagnostic")),
                dict(reason="build-script-executed"),
            ]
        self.fake.alter = alter
        opts = ["--git", str(self.root / "git"), "--toolchain-bin", str(self.root / "bin"),
                "--cargo-home", str(self.root / "cache"), "--revision", REV, "--out", str(self.out)]
        with patch.dict(source["main"].__globals__, HERE=self.root/"repo/tools", runner=lambda *a: self.fake), \
                patch.object(sys, "stdout", io.StringIO()) as stdout, \
                patch.object(sys, "stderr", io.StringIO()) as stderr:
            self.assertEqual(source["main"](opts), 0)
        self.assertEqual(stderr.getvalue(), "")
        self.assertNotIn("private", stdout.getvalue())
        pins = json.loads(stdout.getvalue())
        self.assertEqual(pins["revision"], REV)
        self.assertEqual(set(pins["files"]), {X86, X64})
        build = source["PAIR"]["verify"](self.out, REV, pins["source_sha256"])
        self.assertEqual(hashlib.sha256(source["PAIR"]["canonical"](build)).hexdigest(),
                         pins["build_sha256"])
        self.assertEqual(pins["runtime"], "unverified")


if __name__ == "__main__":
    unittest.main()
