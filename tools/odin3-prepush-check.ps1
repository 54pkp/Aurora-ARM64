#requires -Version 5.1
<#
.SYNOPSIS
  Run the offline Odin3 pre-push gates, serially, from a Windows worktree.
.DESCRIPTION
  -DryRun prints the exact gate plan without reading a bootstrap, changing the
  environment, running Git/Python/Cargo/WSL, or writing to disk. It is not a pass.
  Real runs use only local caches; builds execute trusted repository code.
  The optional bootstrap is DATA, never dot-sourced: either a .psd1 hashtable
  of the supported environment variables or the W194 odin-dev layout marker.
  Supply only trusted tool/cache paths. The legacy W194 script itself runs a
  build, so its contents are deliberately never executed. Direct overrides win.
.EXAMPLE
  .\tools\odin3-prepush-check.ps1 -DryRun
.EXAMPLE
  .\tools\odin3-prepush-check.ps1 -BaseRef origin/codex/linux-arm64 -CargoTargetDir D:\cache\arm -ZigCC D:\tools\zigcc.exe
#>
[CmdletBinding()]
param(
    [string]$RepoRoot,
    [string]$EnvBootstrapScript,
    [string]$CargoTargetDir,
    [string]$ZigCC,
    [string]$BaseRef,
    [string]$Python = 'python',
    [string]$ResumeWslDistro,
    [switch]$RequireResumeRuntime,
    [switch]$SkipWorkspaceCheck,
    [switch]$DryRun
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
if (-not $RepoRoot) { $RepoRoot = Split-Path -Parent $PSScriptRoot }
$target = 'aarch64-unknown-linux-gnu'
$root = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($RepoRoot)
$vendor = (Join-Path $root 'vendor\epaint').Replace('\','/')
if ($vendor.Contains("'")) { throw "Unsupported apostrophe in epaint path: $vendor" }
$deckArgs = @('--config', "patch.crates-io.epaint.path='$vendor'", 'check', '--locked', '--offline', '--manifest-path', 'tools/odin3-decky-host-check/Cargo.toml', '--target', $target, '--all-targets')
$i18nArgs = @('test','--locked','--offline','-p','i18n')
$wsArgs = @('check','--locked','--offline','--target',$target,'--all-targets','-p','vk_overlay','-p','client','-p','depot','-p','steamclient','-p','aurora')
$pyFiles = @('tools/odin3-scanout-test.py','tools/odin3-decky-capabilities.py','tools/odin3-g11-g13-probe.py','tools/test_odin3_resume.py')
Write-Host ('Repo: {0}' -f $root)
Write-Host ('1 STATIC: tracked + untracked Rust hygiene; new gap*.rs vs merge-base ({0}); forbidden power writes; verified endpoint ownership, no-follow and per-call confirmation; settings/power.rs exports' -f $(if ($BaseRef) { $BaseRef } else { 'upstream or codex/linux-arm64' }))
Write-Host ('2 I18N: cargo ' + ($i18nArgs -join ' '))
Write-Host ('3 DECKY: cargo ' + ($deckArgs -join ' '))
Write-Host ('4 RESUME: materialize tools/test_odin3_resume.py fixture; cargo check --offline --tests --target ' + $target + ' --manifest-path <temporary>/Cargo.toml')
if ($ResumeWslDistro) { Write-Host "4b RUNTIME: wsl.exe --distribution $ResumeWslDistro --cd $root --exec python3 -B tools/test_odin3_resume.py" }
else { Write-Host '4b RUNTIME: deferred (Linux loopback D-Bus; set -ResumeWslDistro to run locally)' }
Write-Host ('5 WORKSPACE: ' + $(if ($SkipWorkspaceCheck) { 'SKIP (-SkipWorkspaceCheck)' } else { 'cargo ' + ($wsArgs -join ' ') }))
Write-Host ('6 PYTHON: py_compile (temporary bytecode only): ' + ($pyFiles -join ', ') + '; unittest: tools/odin3-decky-host-check/test_check.py')
if ($EnvBootstrapScript) { Write-Host ('Environment data/preset: ' + $EnvBootstrapScript) }
if ($DryRun) { Write-Host 'DRY RUN ONLY: no gate or bootstrap executed; no results claimed.'; return }

function Invoke-Program([string]$File, [string[]]$Arguments) {
    & $File @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "$File exited $LASTEXITCODE" }
}
function Invoke-PythonSource([string]$Source, [string[]]$Arguments) {
    $Source | & $Python -I -B - @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Python gate exited $LASTEXITCODE" }
}
$oldEnv = @{}
function Set-LocalEnv([string]$Name,[string]$Value) {
    if (-not $oldEnv.ContainsKey($Name)) { $oldEnv[$Name] = [Environment]::GetEnvironmentVariable($Name,'Process') }
    [Environment]::SetEnvironmentVariable($Name,$Value,'Process')
}
function Set-GateEnvironment {
    $allowed = @('PATH','CARGO_HOME','CARGO_TARGET_DIR','OPENSSL_LIB_DIR','OPENSSL_INCLUDE_DIR','CC_aarch64_unknown_linux_gnu','AR_aarch64_unknown_linux_gnu','CFLAGS_aarch64_unknown_linux_gnu','PKG_CONFIG_ALLOW_CROSS','PKG_CONFIG_PATH','PKG_CONFIG_LIBDIR','PKG_CONFIG_SYSROOT_DIR','CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER','CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS','ZIG_LOCAL_CACHE_DIR','ZIG_GLOBAL_CACHE_DIR','GATE_ZIGLD_SHIM')
    if ($EnvBootstrapScript) {
        $file = Get-Item -LiteralPath $EnvBootstrapScript -ErrorAction Stop
        if ($file.Extension -ieq '.psd1') {
            $values = Import-PowerShellDataFile -LiteralPath $file.FullName
        } elseif ($file.FullName -match '[\\/]target[\\/]odin-dev[\\/]r5-logs[\\/]takeover-20261220[\\/]w194-local-check\.ps1$') {
            $dev = $file.Directory.Parent.Parent.FullName
            $sys = $dev.Replace('\','/') + '/odin3-sysroot'
            $values = @{
                PATH = "$dev\rust\bin;$dev\ucrt64\bin;$env:PATH"
                CARGO_HOME = "$dev\cargo-home"; CARGO_TARGET_DIR = "$dev\arm-check"
                OPENSSL_LIB_DIR = "$dev\debian\usr\lib\aarch64-linux-gnu"; OPENSSL_INCLUDE_DIR = "$dev\debian\usr\include"
                CC_aarch64_unknown_linux_gnu = "$dev\zigcc.exe"; AR_aarch64_unknown_linux_gnu = "$dev\zigar.exe"
                CFLAGS_aarch64_unknown_linux_gnu = "-I$dev\debian\usr\include\aarch64-linux-gnu"
                PKG_CONFIG_ALLOW_CROSS = '1'; PKG_CONFIG_PATH = "$dev\debian\usr\lib\pkgconfig"
                PKG_CONFIG_LIBDIR = "$dev\debian\usr\lib\pkgconfig"; PKG_CONFIG_SYSROOT_DIR = "$dev\debian"
                CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER = "$dev\zigld.cmd"
                CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-L native=$sys -C link-arg=-Wl,--allow-shlib-undefined -C link-arg=$sys/libzstd.so.1 -C link-arg=$sys/libz.so.1 -C link-arg=-Wl,--defsym=__isoc23_strtol=strtol"
                ZIG_LOCAL_CACHE_DIR = "$dev\zig-cache"; ZIG_GLOBAL_CACHE_DIR = "$dev\zig-global"
                GATE_ZIGLD_SHIM = "$dev\odin3-sysroot\isoc23_strtol_shim.o"
            }
        } else { throw 'Executable bootstrap not supported. Use the documented W194 layout marker or audited literal .psd1 environment data.' }
        foreach ($k in $values.Keys) {
            if (($k -notin $allowed) -or ($values[$k] -isnot [string])) { throw "Unsupported environment entry: $k" }
        }
        foreach ($k in $values.Keys) { Set-LocalEnv $k $values[$k] }
    }
    if ($CargoTargetDir) { Set-LocalEnv CARGO_TARGET_DIR $CargoTargetDir }
    if ($ZigCC) { Set-LocalEnv CC_aarch64_unknown_linux_gnu $ZigCC }
}

$staticCheck = @'
import fnmatch, os, re, subprocess, sys
from pathlib import Path
root = Path(sys.argv[1]).resolve()
def git(*args):
    return subprocess.check_output(["git", "-C", str(root), *args])
def paths(data):
    return {os.fsdecode(p) for p in data.split(b"\0") if p}
base = None
for ref in ([sys.argv[2]] if len(sys.argv) > 2 else ["origin/codex/linux-arm64", "codex/linux-arm64", "@{upstream}"]):
    if not ref or ref.startswith("-"):
        continue
    rev = subprocess.run(["git", "-C", str(root), "merge-base", "HEAD", ref], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if rev.returncode == 0:
        base = rev.stdout.decode("ascii").strip()
        break
if not base:
    sys.exit("Missing integration base: supply -BaseRef <trusted local revision>.")
files = paths(git("ls-files", "-z", "--cached", "--others", "--exclude-standard"))
original = paths(git("ls-tree", "-rz", "--name-only", base))
issues = []
for n in sorted(files - original):
    if fnmatch.fnmatchcase(Path(n).name.lower(), "gap*.rs") and (root/n).is_file():
        issues.append("new gap*.rs: " + n)
def blank(match):
    return re.sub(r"[^\n]", " ", match.group())
# Mask strings and comments for Rust token/brace matching; preserve source offsets.
lex = re.compile(r'//[^\n]*|/\*.*?\*/|(?:br|r)(?P<h>#{0,32})".*?"(?P=h)|b?"(?:\\.|[^"\\])*"|b?\'(?:\\.|[^\'\\\n])\'', re.S)
comments = re.compile(r'//[^\n]*|/\*.*?\*/', re.S)
cfgtest = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:#\s*\[[^\]]*\]\s*)*(?:(?:pub(?:\([^)]*\))?|unsafe|async)\s+)*(?:mod|fn)\s+\w+[^{;]*\{")
def rust_prod(source, mask):
    # Drop only annotated test items, not all items below the first cfg(test).
    intervals = []
    for cfg in cfgtest.finditer(mask):
        depth = 1
        for b in re.finditer("[{}]", mask[cfg.end():]):
            depth += 1 if b.group() == "{" else -1
            if depth == 0:
                intervals.append((cfg.start(), cfg.end()+b.end()))
                break
    chars = list(source)
    for lo, hi in intervals:
        chars[lo:hi] = re.sub(r"[^\n]", " ", source[lo:hi])
    return "".join(chars)
def cargo_source(n):
    return n.startswith(("apps/", "crates/", "packaging/", "tools/")) and not any(p in {"test", "tests", "fixtures", "examples"} for p in Path(n).parts[:-1])
# Look for direct writes or an assigned literal passed to a write sink. Simple
# source gate, not a proof about dynamically assembled paths or arbitrary IO.
pathpat = r"/run/vela-npu/power(?:/|(?=[\"']))"
sink = r"(?:\b(?:fs::write|File::create(?:_new)?|write_file|write_bytes|write_text|writeFile(?:Sync)?|createWriteStream|Set-Content|Out-File)\s*[\s(]|\b(?:tee|dd)\s+|(?<![=>-])>{1,2}\s*)"
# Imported path constants are still sensitive when there is no literal in that file.
# No source file, including the reviewed owners, is exempt from the legacy ban.
power_ref = re.compile(pathpat + r"|\b(?:FORBIDDEN_NPU_PREFIX|ODIN3_NPU_RUNTIME_DIR)\b", re.I)
def forbidden(source, refs=power_ref):
    aliases = {m.group(1) for m in re.finditer(r'(?:\b(?:let\s+(?:mut\s+)?|const\s+|static\s+))?(\b[A-Za-z_]\w*)(?:\s*:\s*[^=;\n]+)?\s*=\s*[^;\n]{0,60}?' + "(?:" + refs.pattern + ")", source, re.I)}
    path_or_var = r"(?:" + refs.pattern + (r"|\b(?:"+"|".join(map(re.escape, aliases))+r")\b" if aliases else "") + ")"
    pat = re.compile(sink + r"[^;\n]{0,300}?" + path_or_var + "|" + path_or_var + r"[^\n;]{0,160}?\.(?:write_text|write_bytes)\s*\(|\bopen\s*\(\s*[^;\n]{0,160}?" + path_or_var + r"[^;\n]{0,160}?,\s*['\"](?:[wax+]|r[bt]?\+)|\.write\s*\(\s*true\s*\)[^;]{0,200}?\.open\s*\(\s*[^;]{0,100}?" + path_or_var, re.I)
    direct_fd = re.compile(r"\b(?:os\.)?open(?:at)?\s*\([^;\n]{0,200}?" + path_or_var
                           + r"[^;\n]{0,140}?\bO_(?:WRONLY|RDWR|TRUNC|CREAT|APPEND)\b", re.I)
    yield from pat.finditer(source)
    yield from direct_fd.finditer(source)

# Fixed production owners, not per-file exemptions. A direct path-based write in
# either owner is still a failure. Gate the reviewed source structure, not its comments.
ARMADA = "apps/desktop/src/bigpicture/system/armada_power.rs"
STANDARD = "apps/desktop/src/bigpicture/quick_access/decky/loader/standard.rs"
OWNERS = {ARMADA, STANDARD}
verified_ref = re.compile(r"(?:vela-npu/(?:diag/)?power_mode|odin3-npu-governor/config\.bin)(?=[\"'/\s)]|$)", re.I)

def code_and_literals(source):
    return lex.sub(lambda token: blank(token) if token.group().startswith(("//", "/*")) else token.group(), source)

def balanced(s, start, left, right):
    depth = 0
    for i in range(start, len(s)):
        if s[i] == left:
            depth += 1
        elif s[i] == right:
            depth -= 1
            if not depth:
                return s[start + 1:i]
    return ""

def function(s, name):
    m = re.search(r"\bfn\s+" + re.escape(name) + r"\s*\([^;{}]*\)[^;{}]*\{", s)
    return balanced(s, m.end()-1, "{", "}") if m else ""

def reserved_body(s):
    m = re.search(r"if\s+(?:Self|HostSafetyPolicy)::reserved_npu_method\s*\(\s*method\s*\)\s*\{", s)
    return balanced(s, m.end()-1, "{", "}") if m else ""

def dispatch_gates(s):
    # The ordinary Confirmed arm can also represent a replay. Require a fresh
    # explicit NPU decision and reject fallback to other loader dispatch.
    for name in ("base_access", "access_with_writer"):
        branch = reserved_body(function(s, name))
        if ("Access::Confirm" not in branch or "Access::Denied" not in branch
                or "Access::ReadOnly" in branch or not re.search(r"\breturn\b", branch)):
            yield "reserved NPU access must return only per-call Confirm or Denied in " + name
    route = reserved_body(function(s, "call_with_timeout"))
    if not re.search(r"\breturn\s+self\.call_npu\s*\(", route):
        yield "reserved NPU call must branch to call_npu before generic dispatch"
    call = function(s, "call_npu")
    approved = re.search(r"\blet\s+Approval::ExplicitConfirm\s*\((\w+)\)\s*=\s*approval\s*else\s*\{\s*return\s+Err\s*\(", call)
    validate = re.search(r"\bNpuChange::(?:parse|from_rpc)\s*\(", call)
    seq = (re.search(r"\bif\s+self\.last_confirmation\.fetch_max\s*\(\s*" + re.escape(approved[1])
                     + r"\s*,[^)]*\)\s*>=\s*" + re.escape(approved[1]) + r"\s*\{\s*return\s+Err\s*\(", call)
           if approved else None)
    send = re.search(r"\bself\.dispatch(?:_request)?\s*\(", call)
    if not (approved and seq and validate and send and max(approved.start(), seq.start(), validate.start()) < send.start()):
        yield "call_npu must reject non-explicit/replayed approval and validate the typed change before dispatch"

def owned_fd_gate(s, require_walk=True):
    # The declared ABI pins directory descriptors. A path-based writer, even
    # with final-component NOFOLLOW, is not equivalent to this operation.
    for m in re.finditer(r"\b(?:fs::write|File::create(?:_new)?)\s*\(|\.(?:write|append|truncate|create|create_new)\s*\(\s*true\s*\)", s):
        yield m.start(), "unreviewed path-based write in the NPU owner"
    for m in re.finditer(r"\b(?:(?:libc|nix|rustix)::(?:fs::|fcntl::)?)?open(at)?\s*\(", s):
        args = balanced(s, m.end()-1, "(", ")")
        if m[1] is None:
            if re.search(r"\b(?:O_|OFlags::)(?:WRONLY|RDWR|TRUNC|CREAT|APPEND|TMPFILE)\b", args):
                yield m.start(), "path-based writable open is not a directory-fd walk"
            continue
        # Review unknown flag plumbing instead of trusting a named helper. Accept
        # inline no-follow, or a locally immutable flag binding carrying it.
        parts = [x.strip() for x in re.split(r",(?![^()]*\))", args)]
        flags = parts[2] if len(parts) >= 3 else ""
        if re.fullmatch(r"\w+", flags):
            local = re.split(r"\bfn\s+\w+", s[:m.start()])[-1]
            bindings = list(re.finditer(r"\blet\s+" + re.escape(flags) + r"(?:\s*:[^=;{}]+)?\s*=\s*([^;{}]+);", local))
            flags = bindings[-1][1] if bindings else ""
        if (not parts or "AT_FDCWD" in parts[0] or
                not re.search(r"\b(?:O_NOFOLLOW|NOFOLLOW)\b", flags) or
                re.search(r"\b(?:O_|OFlags::)(?:CREAT|TRUNC|APPEND|TMPFILE)\b", flags)):
            yield m.start(), "openat must use a pinned directory and explicit no-follow non-creating flags"
    # Enabling the file-backed adapter requires an actual fd-relative walk or
    # separately reviewed equivalent, never an owner-name exception.
    if require_walk and not re.search(r"\bopenat\s*\(", s):
        yield 0, "missing reviewed descriptor-relative endpoint open"

owner_src = {}
for n in sorted(files):
    p = root/n
    if not p.is_file() or p.is_symlink() or root not in p.resolve().parents:
        continue
    desktop = n.startswith("apps/desktop/src/") and n.endswith(".rs")
    prod = cargo_source(n) and p.suffix.lower() in {".rs",".py",".sh",".js",".mjs",".c",".cpp",".ps1",""}
    if not desktop and not prod:
        continue
    if n == "tools/odin3-prepush-check.ps1" or p.name.startswith(("test_", "test-")) or p.stem == "tests":
        if not desktop:
            continue
        prod = False
    data = p.read_bytes()
    if b"\0" in data:
        continue
    s = data.decode("utf-8", "replace")
    mask = lex.sub(blank, s) if desktop else None
    if desktop:
        for pattern, why in ((r"#!\s*\[\s*allow\s*\([^)]*\bdead_code\b[^)]*\)\s*\]", "blanket allow(dead_code)"), (r"\bbi\s*\(", "residual bi(")):
            for m in re.finditer(pattern, mask):
                issues.append("%s:%d: %s" % (n, s.count("\n",0,m.start())+1,why))
    if prod and (n in OWNERS or power_ref.search(s) or verified_ref.search(s)):
        if p.suffix == ".rs":
            s = rust_prod(s, mask if mask is not None else lex.sub(blank,s))
            s = code_and_literals(s)
            # Preserve Rust source strings for actual path matching; test bodies are already blanked.
        s = re.sub(r"(?m)^\s*(?://[/!]?|#(?!\[)|\*)[^\n]*", blank, s)
        for m in forbidden(s):
            issues.append("%s:%d: possible NPU power write; review exact sink" % (n, s.count("\n",0,m.start())+1))
        if verified_ref.search(s):
            for m in forbidden(s, verified_ref):
                if n in OWNERS and re.match(r"(?:os\.)?openat\s*\(", m.group(), re.I):
                    continue  # separately verified for pinned dirfd and no-follow below
                issues.append("%s:%d: direct/unpinned write to verified endpoint is not permitted" % (n, s.count("\n",0,m.start())+1))
        if n in OWNERS:
            owner_src[n] = s
enabled = (any(verified_ref.search(s) or re.search(r"\bopenat\s*\(", s) for s in owner_src.values()) or
           re.search(r"\bconst\s+NPU_WRITER\b[^;]*=\s*Some\s*\(", owner_src.get(STANDARD, "")))
if enabled:
    for issue in dispatch_gates(lex.sub(blank, owner_src.get(STANDARD, ""))):
        issues.append(STANDARD + ": " + issue)
    for n, src in owner_src.items():
        if not verified_ref.search(src) and not re.search(r"\bopenat\s*\(", src):
            continue
        for pos, issue in owned_fd_gate(lex.sub(blank, src), require_walk=n == ARMADA):
            issues.append("%s:%d: %s" % (n, src.count("\n",0,pos)+1,issue))
# The settings power helpers are intentionally private after their callers moved
# to guarded, scope-bound transactions. Keep the four actual public interfaces,
# and require the production definitions and edges instead of exporting stubs.
POWER_SETTINGS = "apps/desktop/src/bigpicture/settings/power.rs"
POWER_PAGES = "apps/desktop/src/bigpicture/steam_ui/settings_pages.rs"
POWER_PREFS = "apps/desktop/src/bigpicture/system/display_ergonomics.rs"
POWER_APP = "apps/desktop/src/app.rs"
POWER_FILES = (POWER_SETTINGS, POWER_PAGES, POWER_PREFS, POWER_APP, ARMADA)
power_defs = (
    (POWER_SETTINGS, "power_rows", True),
    (POWER_SETTINGS, "step_power_sleep_preset", True),
    (POWER_SETTINGS, "format_power_sleep_mins", True),
    (POWER_SETTINGS, "save_charge_limit_policy_to_disk", False),
    (POWER_SETTINGS, "observe_power_preferences", False),
    (POWER_SETTINGS, "read_sleep_pref", False),
    (POWER_SETTINGS, "sleep_timeout_selection", False),
    (POWER_SETTINGS, "append_idle_policy_readback", False),
    (POWER_SETTINGS, "queue_power_edit", False),
    (POWER_SETTINGS, "launch_power_preference", False),
    (POWER_SETTINGS, "perform_power_preference", False),
    (POWER_SETTINGS, "preference_io_current", False),
    (POWER_SETTINGS, "complete_power_preference", False),
    (POWER_SETTINGS, "complete", False),
    (POWER_SETTINGS, "take", False),
    (POWER_SETTINGS, "accepts", False),
    (POWER_SETTINGS, "bump_sleep_preference_revision", False),
    (POWER_PREFS, "persist_preference_fields_checked", True),
    (POWER_SETTINGS, "read_charge_pref", False),
    (POWER_SETTINGS, "persist_charge_policy_with", False),
    (POWER_SETTINGS, "charge_edit", False),
    (POWER_SETTINGS, "advance_saved_charge_apply", False),
    (POWER_SETTINGS, "spawn_hardware_charge_limit", False),
    (POWER_PREFS, "persist_preference_fields", True),
    (POWER_PREFS, "persist_preference_fields_at", False),
    (POWER_PREFS, "save_json_atomic_private", True),
    (POWER_APP, "tick_power_and_battery_policies", False),
    (ARMADA, "apply_charge_request_blocking", True),
    (ARMADA, "run_charge_transaction_with_readback_settle", False),
)

def power_mask(source):
    mask = lex.sub(blank, source)
    mask = rust_prod(mask, mask)
    # Also exclude standalone #[test] functions (the shared production
    # scanner already excludes cfg(test) items). Do not let a fixture
    # satisfy a missing production path.
    test = re.compile(r"#\s*\[\s*test\s*\]\s*(?:#\s*\[[^\]]*\]\s*)*(?:(?:pub(?:\([^)]*\))?|unsafe|async)\s+)*fn\s+\w+[^;{}]*\{")
    chars = list(mask)
    for m in test.finditer(mask):
        body = balanced(mask, m.end()-1, "{", "}")
        end = m.end()+len(body)+1
        chars[m.start():end] = re.sub(r"[^\n]", " ", mask[m.start():end])
    return "".join(chars)

def power_decl(source, name):
    return re.search(r"\b(?P<public>pub(?:\([^)]*\))?\s+)?fn\s+(?P<name>"
                     + re.escape(name) + r")\b(?:\s*<[^;{}\n]*>)?\s*\([^;{}]*\)[^;{}]*\{", source)

def power_call(name):
    return r"\b" + re.escape(name) + r"\s*\("

# These are deliberately scoped to the actual caller bodies. A declaration,
# comment, test, unrelated reference or pub-only no-op is not the old contract.
power_edges = (
    (POWER_SETTINGS, "power_rows", "observe_power_preferences", power_call("observe_power_preferences")),
    (POWER_SETTINGS, "power_rows", "charge_edit", power_call("charge_edit")),
    (POWER_SETTINGS, "power_rows", "sleep_timeout_selection", power_call("sleep_timeout_selection")),
    (POWER_SETTINGS, "sleep_timeout_selection", "step_power_sleep_preset", power_call("step_power_sleep_preset")),
    (POWER_SETTINGS, "power_rows", "append_idle_policy_readback", power_call("append_idle_policy_readback")),
    (POWER_SETTINGS, "append_idle_policy_readback", "format_power_sleep_mins", power_call("format_power_sleep_mins")),
    # The UI now queues work and consumes a scoped receipt on a later frame.
    # Require both ends of the mailbox; test-only synchronous saves do not count.
    (POWER_SETTINGS, "power_rows", "sleep edit", r"\bqueue_power_edit\s*\([^;{}]*PowerPreferenceWork::Sleep\s*\{"),
    (POWER_SETTINGS, "charge_edit", "charge edit", r"\bqueue_power_edit\s*\([^;{}]*PowerPreferenceWork::Charge\s*\{"),
    (POWER_SETTINGS, "queue_power_edit", "admit edit", r"\bio\.start\s*\(\s*work\s*,"),
    (POWER_SETTINGS, "queue_power_edit", "launch_power_preference", power_call("launch_power_preference")),
    (POWER_SETTINGS, "observe_power_preferences", "read preferences", r"\bio\.start\s*\(\s*PowerPreferenceWork::Read\s*,"),
    (POWER_SETTINGS, "observe_power_preferences", "launch_power_preference", power_call("launch_power_preference")),
    (POWER_SETTINGS, "launch_power_preference", "worker and completion",
     r"\bspawn_blocking\s*\([\s\S]*?\bperform_power_preference\s*\([\s\S]*?\bcomplete_power_preference\s*\(\s*&ctx\s*,\s*ticket\.id\s*,\s*terminal\s*\)"),
    (POWER_SETTINGS, "perform_power_preference", "preference_io_current", power_call("preference_io_current")),
    (POWER_SETTINGS, "preference_io_current", "ticket identity", r"\bpending\.id\s*==\s*ticket\.id\s*\)\s*&&\s*io\.accepts\s*\("),
    (POWER_SETTINGS, "complete_power_preference", "publish terminal", r"\bio\.complete\s*\(\s*id\s*,\s*terminal\s*\)"),
    (POWER_SETTINGS, "complete", "reject stale or duplicate completion",
     r"ticket\.id\s*!=\s*id\s*\)\s*\|\|\s*self\.inbox\.is_some\(\)\s*\{\s*return\s+false\s*;\s*\}\s*self\.inbox\s*=\s*Some\(result\)"),
    (POWER_SETTINGS, "observe_power_preferences", "receive ticket", r"\bio\.take\s*\(\s*now\s*,\s*frame\s*\)"),
    (POWER_SETTINGS, "take", "reject stale receipt", r"if\s+!self\.accepts\s*\(\s*&ticket\s*,\s*now\s*,\s*frame\s*\)\s*\{[^{}]*return\s+None\s*;"),
    (POWER_SETTINGS, "accepts", "visit and lease", r"self\.view_live\s*\(\s*ticket\.view\s*,\s*frame\s*\)\s*&&[^;{}]*age\s*<\s*POWER_PREFERENCE_LEASE\b"),
    (POWER_SETTINGS, "perform_power_preference", "read_charge_pref", r"charge:\s*observed_preference\s*\(\s*read_charge_pref\s*\("),
    (POWER_SETTINGS, "perform_power_preference", "read_sleep_pref", r"sleep:\s*observed_preference\s*\(\s*read_sleep_pref\s*\("),
    (POWER_SETTINGS, "perform_power_preference", "checked sleep save",
     r"display_ergonomics::persist_preference_fields_checked\s*\(\s*&path\s*,\s*before\s*,\s*after\s*,\s*PowerSleepPolicy::default\(\)\s*,\s*current\s*,?\s*\)"),
    (POWER_SETTINGS, "perform_power_preference", "read back failed sleep save", r"Err\(_\)\s*=>\s*observed_preference\s*\(\s*read_sleep_pref\s*\(\s*&path\s*\)"),
    (POWER_SETTINGS, "observe_power_preferences", "publish successful sleep receipt",
     r"PowerPreferenceResult::Sleep\s*\{[^{}]*\}\s*=>\s*\{[^{}]*observed\.sleep\s*=\s*actual\s*;[^{}]*if\s+error\.is_none\(\)\s*\{\s*bump_sleep_preference_revision\(d\)"),
    (POWER_SETTINGS, "bump_sleep_preference_revision", "revision signal", r"\bId::unique\s*\(\s*display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY\s*\)"),
    (POWER_SETTINGS, "bump_sleep_preference_revision", "publish revision", r"\bd\.insert_temp\s*\(\s*key\s*,\s*next\s*\)"),
    (POWER_PREFS, "persist_preference_fields_checked", "forward current guard",
     r"\bpersist_preference_fields_at\s*\(\s*path\s*,\s*expected\s*,\s*desired\s*,\s*defaults\s*,\s*false\s*,\s*current\s*\)"),
    (POWER_PREFS, "persist_preference_fields_at", "reject stale file and scope before write",
     r"read\(\)\?\s*!=\s*revision\s*\|\|\s*!current\(\)\s*\{[^{}]*return\s+Err\([^{}]*\}\s*save_json_atomic_private\s*\("),
    (POWER_PREFS, "persist_preference_fields", "persist_preference_fields_at", power_call("persist_preference_fields_at")),
    (POWER_PREFS, "persist_preference_fields_at", "private atomic save/readback", r"\bsave_json_atomic_private\s*\([^;{}]*\)\s*\?\s*;[\s\S]*?\bread\s*\(\s*\)\s*\?"),
    (POWER_APP, "tick_power_and_battery_policies", "read revision signal", r"\bd\.get_temp\s*::<u64>\s*\(\s*egui::Id::unique\s*\(\s*POWER_SLEEP_POLICY_REV_CTX_KEY\s*\)\s*\)"),
    (POWER_APP, "tick_power_and_battery_policies", "reload signalled policy", r"\bself\.power_sleep_policy_cache\.get_or_reload\s*\(\s*now\s*,\s*ctx_rev\s*,"),
    (POWER_SETTINGS, "save_charge_limit_policy_to_disk", "persist_charge_policy_with", power_call("persist_charge_policy_with")),
    (POWER_SETTINGS, "save_charge_limit_policy_to_disk", "read_charge_pref", power_call("read_charge_pref")),
    (POWER_SETTINGS, "perform_power_preference", "charge save result",
     r"let\s+saved\s*=\s*save_charge_limit_policy_to_disk\s*\(\s*\*before\s*,\s*\*after\s*,\s*\|\|\s*current\(\)\s*&&\s*gate\.live\(ctx\)\s*\)\.is_ok\(\)"),
    (POWER_SETTINGS, "perform_power_preference", "report charge save", r"PowerPreferenceResult::Charge\s*\{\s*observed\s*,\s*saved\s*\}"),
    (POWER_SETTINGS, "save_charge_limit_policy_to_disk", "checked atomic save and readback",
     r"display_ergonomics::persist_preference_fields_checked\s*\(\s*&path\s*,\s*&previous\s*,\s*&policy\s*,[^;]*current\(\)[^;]*\)\?\s*;\s*if\s+saved\.sanitized\(\)\s*!=\s*policy\s*\|\|\s*read_charge_pref\(&path\)\?\s*!=\s*Some\(policy\)"),
    (POWER_SETTINGS, "persist_charge_policy_with", "write followed by readback", r"\bwrite\s*\(\s*\)\s*\?\s*;[\s\S]*?\bread\s*\(\s*\)\s*\?"),
    (POWER_SETTINGS, "observe_power_preferences", "retire wrong source", r"if\s+\*scope\s*!=\s*gate\.scope\s*\{\s*observed\.charge\s*=\s*None\s*;"),
    (POWER_SETTINGS, "observe_power_preferences", "saved charge receipt",
     r"if\s+saved\s*\{\s*if\s+let\s+Some\(apply\)\s*=\s*candidate\.clone\(\)\.filter\(\|apply\|\s*actual\s*==\s*Some\(apply\.policy\)\)\s*\{\s*io\.charge_follow\s*=\s*Some\(SavedChargeApply"),
    (POWER_SETTINGS, "power_rows", "advance_saved_charge_apply", power_call("advance_saved_charge_apply")),
    (POWER_SETTINGS, "advance_saved_charge_apply", "same saved and live scope",
     r"prefs\.same_charge\(follow\.saved\)\s*&&\s*prefs\.charge\s*==\s*Some\(follow\.apply\.policy\)\s*;\s*let\s+same_scope\s*=\s*allowed\s*&&\s*scope\s*==\s*follow\.apply\.scope\s*&&\s*io\.view_live\(follow\.ticket\.view,\s*frame\)\s*&&\s*saved_matches\s*;\s*if\s+same_scope\s*\{"),
    (POWER_SETTINGS, "advance_saved_charge_apply", "same ticket and live device",
     r"io\.accepts\(&follow\.ticket,\s*now,\s*frame\)\s*&&\s*!pending\s*&&\s*same_epoch\s*\{\s*if\s+view\.writable\(\)\s*==\s*Some\(&follow\.apply\.before\)[^{}]*\{\s*dispatch\s*=\s*Some\(\(follow,\s*io\.charge_authority\)\)"),
    (POWER_SETTINGS, "advance_saved_charge_apply", "single hardware dispatch",
     r"if\s+let\s+Some\(\(follow,\s*authority\)\)\s*=\s*dispatch\s*\{[^{}]*CHARGE_REQUEST\.compare_exchange\([^{}]*\.is_ok\(\)\s*\{\s*spawn_hardware_charge_limit\s*\("),
    (POWER_SETTINGS, "spawn_hardware_charge_limit", "read_charge_pref", power_call("read_charge_pref")),
    (POWER_SETTINGS, "spawn_hardware_charge_limit", "apply_charge_request_blocking", power_call("armada_power::apply_charge_request_blocking")),
    (ARMADA, "apply_charge_request_blocking", "run_charge_transaction_with_readback_settle", power_call("run_charge_transaction_with_readback_settle")),
    (ARMADA, "apply_charge_request_blocking", "guarded hardware command", power_call("charge_guarded_command")),
    (ARMADA, "run_charge_transaction_with_readback_settle", "prewrite identity",
     r"if\s+probe\(\)\s*!=\s*ChargeProbe::Writable\(request\.before\.clone\(\)\)\s*\|\|\s*!current\(\)\s*\{\s*return\s+ChargeResult::Stale\s*;"),
    (ARMADA, "run_charge_transaction_with_readback_settle", "write followed by same-generation probe",
     r"\bwrite\s*\(&request\.before\.generation,\s*level\)[\s\S]*?match\s+probe\(\)\s*\{[^{}]*c\.generation\s*==\s*request\.before\.generation[\s\S]*?let\s+mut\s+observed\s*=\s*read_same_gen\(\)"),
    (ARMADA, "run_charge_transaction_with_readback_settle", "require observed device level",
     r"if\s+accepted\s*&&\s*observed\s*==\s*Some\(expected\)\s*\{[\s\S]*?ChargeResult::Applied\(expected\)"),
)
power_route = r"\bPOWER\s*=>\s*power::power_rows\s*\("

def power_path_gates(sources):
    bodies = {}
    for path, name, public in power_defs:
        src = sources.get(path, "")
        m = power_decl(src, name)
        if m is None or (public and m["public"] is None):
            yield path + " missing " + ("export: " if public else "production function: ") + name
            continue
        bodies[path, name] = balanced(src, m.end()-1, "{", "}")
    if not re.search(power_route, sources.get(POWER_PAGES, "")):
        yield POWER_PAGES + " missing POWER settings route to power::power_rows"
    for path, name, target, pat in power_edges:
        if not re.search(pat, bodies.get((path, name), "")):
            yield path + " missing production path: " + name + " -> " + target

def power_path_selftest(sources):
    # Regression on the same in-memory production masks. Remove each required
    # definition in turn, leaving its callers intact; disconnect each path in
    # its caller body while leaving its other occurrences and declaration.
    # Neither operation touches the source tree or runs production code.
    for path, name, public in power_defs:
        src = sources[path]
        m = power_decl(src, name)
        mutated = dict(sources)
        mutated[path] = src[:m.start("name")] + "_" * len(name) + src[m.end("name"):]
        expected = path + " missing " + ("export: " if public else "production function: ") + name
        if expected not in set(power_path_gates(mutated)):
            yield "power gate self-test accepted missing definition: " + name
    for path, name, target, pat in power_edges:
        src = sources[path]
        m = power_decl(src, name)
        body = balanced(src, m.end()-1, "{", "}")
        # Mask the matching witness without changing brace structure; other
        # paths can also fail, but this precise missing edge must be reported.
        changed = re.sub(pat, lambda x: re.sub(r"[^{}\n]", " ", x.group()), body)
        mutated = dict(sources)
        mutated[path] = src[:m.end()] + changed + src[m.end()+len(body):]
        expected = path + " missing production path: " + name + " -> " + target
        if expected not in set(power_path_gates(mutated)):
            yield "power gate self-test accepted disconnected path: " + name + " -> " + target
    mutated = dict(sources)
    mutated[POWER_PAGES] = re.sub(power_route, " ", sources[POWER_PAGES])
    if POWER_PAGES + " missing POWER settings route to power::power_rows" not in set(power_path_gates(mutated)):
        yield "power gate self-test accepted missing POWER settings route"

power_sources = {path: power_mask((root/path).read_text(encoding="utf-8")) for path in POWER_FILES}
power_issues = list(power_path_gates(power_sources))
issues.extend(power_issues)
if not power_issues:
    issues.extend(power_path_selftest(power_sources))
print("Static comparison merge-base:", base)
if issues:
    sys.exit("\n".join(issues))
'@

$resumeCheck = @'
import importlib.util, os, subprocess, sys, types
from pathlib import Path
root, arch = Path(sys.argv[1]), sys.argv[2]
p = root / "tools/test_odin3_resume.py"
spec = importlib.util.spec_from_file_location("odin3_ci_resume_fixture", p)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
called = []
def cross_check(argv, *, cwd, check):
    project = Path(cwd)
    expected = ["cargo","test","--offline","--lib","--jobs","2","--target-dir",str(project/"target")]
    if called or argv != expected or check is not True:
        raise RuntimeError("CI resume fixture changed; review Windows adapter before running")
    called.append(True)
    cmd = ["cargo", "check", "--offline", "--tests", "--target", arch, "--manifest-path", str(project/"Cargo.toml")]
    # Isolated transient workspace; use the existing shared build cache if set.
    # The fixture's copied Cargo.lock is a seed, not the final scratch lockfile.
    print("Resume cross-check:", subprocess.list2cmdline(cmd), flush=True)
    return subprocess.run(cmd, cwd=project, check=True)
fixture.subprocess = types.SimpleNamespace(run=cross_check)
fixture.main()
if not called:
    sys.exit("CI resume fixture did not request a compile")
'@
$pyCheck = @'
import py_compile, sys, tempfile
from pathlib import Path
with tempfile.TemporaryDirectory(prefix="odin3-prepush-pyc-") as temp:
    found = 0
    for i, item in enumerate(sys.argv[1:]):
        path = Path(item)
        if path.is_file():
            py_compile.compile(str(path), cfile=str(Path(temp)/(str(i)+".pyc")), doraise=True)
            found += 1
        else:
            print("SKIP absent optional tool:", path)
    if not found:
        sys.exit("No Python tools found; check the worktree")
'@
$results = New-Object System.Collections.ArrayList
function Run-Gate([string]$Name, [scriptblock]$Action) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $status = 'PASS'; $detail = ''
    Write-Host ("--- " + $Name)
    try { & $Action } catch { $status = 'FAIL'; $detail = $_.Exception.Message; Write-Host $detail }
    $sw.Stop()
    [void]$results.Add([pscustomobject]@{Gate=$Name; Result=$status; Seconds=[math]::Round($sw.Elapsed.TotalSeconds,2); Detail=$detail})
}
function Add-Other([string]$Name,[string]$State,[string]$Reason) {
    [void]$results.Add([pscustomobject]@{Gate=$Name; Result=$State; Seconds=0; Detail=$Reason})
}
$didPush = $false
try {
    Push-Location -LiteralPath $root; $didPush = $true
    Set-GateEnvironment
    Run-Gate '1 static redlines + power exports' {
        $staticArgs = @($root)
        if ($BaseRef) { $staticArgs += $BaseRef }
        Invoke-PythonSource $staticCheck $staticArgs
    }
    Run-Gate '2 i18n' { Invoke-Program 'cargo' $i18nArgs }
    Run-Gate '3 Decky host' {
        Set-LocalEnv 'HOST_CHECK_ROOT' $root
        Set-LocalEnv 'HOST_CHECK_LAUNCHER' (Join-Path $root 'packaging\odin3\decky\start-host')
        Set-LocalEnv 'HOST_CHECK_BRIDGE' (Join-Path $root 'packaging\odin3\decky\bridge.py')
        Set-LocalEnv 'HOST_CHECK_JS' (Join-Path $root 'packaging\odin3\decky\dist\host.js')
        Invoke-Program 'cargo' $deckArgs
    }
    Run-Gate '4a synthetic resume (compile)' { Invoke-PythonSource $resumeCheck @($root,$target) }
    if ($ResumeWslDistro) {
        Run-Gate '4b Linux loopback resume' { Invoke-Program 'wsl.exe' @('--distribution',$ResumeWslDistro,'--cd',$root,'--exec','python3','-B','tools/test_odin3_resume.py') }
    } elseif ($RequireResumeRuntime) { Add-Other '4b Linux loopback resume' 'FAIL' 'A trusted local -ResumeWslDistro is required.' }
    else { Add-Other '4b Linux loopback resume' 'DEFERRED' 'Windows compile is not a Linux runtime test; run on native CI or supply -ResumeWslDistro.' }
    if ($SkipWorkspaceCheck) { Add-Other '5 cross workspace' 'SKIP' '-SkipWorkspaceCheck' }
    else { Run-Gate '5 cross workspace' { Invoke-Program 'cargo' $wsArgs } }
    Run-Gate '6 Python syntax + Decky host driver tests' {
        Invoke-PythonSource $pyCheck $pyFiles
        Invoke-Program $Python @('-I', '-B', 'tools/odin3-decky-host-check/test_check.py')
    }
} catch {
    Add-Other 'setup / environment' 'FAIL' $_.Exception.Message
} finally {
    foreach ($k in $oldEnv.Keys) { [Environment]::SetEnvironmentVariable($k,$oldEnv[$k],'Process') }
    if ($didPush) { Pop-Location }
}
$results | Format-Table -Wrap -AutoSize | Out-Host
if (@($results | Where-Object { $_.Result -eq 'FAIL' }).Count -gt 0) { exit 1 }
if (@($results | Where-Object { $_.Result -ne 'PASS' }).Count -gt 0) { Write-Host 'Partial coverage; SKIP and DEFERRED are not PASS.' }
exit 0
