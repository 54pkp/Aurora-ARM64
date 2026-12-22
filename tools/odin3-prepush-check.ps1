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
power = (root/"apps/desktop/src/bigpicture/settings/power.rs").read_text(encoding="utf-8")
exports = ("power_rows", "save_power_sleep_policy_and_signal", "step_power_sleep_preset", "format_power_sleep_mins", "load_charge_limit_policy_from_disk", "save_charge_limit_policy_to_disk", "spawn_hardware_charge_limit")
for sym in exports:
    if not re.search(r"\bpub(?:\([^)]*\))?\s+fn\s+" + re.escape(sym) + r"\b", lex.sub(blank,power)):
        issues.append("settings/power.rs missing export: " + sym)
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
