#!/usr/bin/env python3
"""Read-only promotion proof. Nothing downloaded is executed or extracted."""
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
from datetime import datetime, timedelta, timezone
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
FLOW = ".github/workflows/linux-arm64.yml"
MAIN = "codex/linux-arm64"
RECEIPT = "Odin3-CI-Provenance-v1"
ROLES = ("steamclient-guest", "steamclient-linux-x64", "linux-arm64", "linux-arm64-tests")
CHECKS = ("steamclient-guest-cache",) + ROLES + ("promotion-record",)
ARTIFACTS = ("odin3-steamclient-guest", "odin3-steamclient-linux-x64", "Aurora-Linux-aarch64",
             "Odin3-Decky-Host-Check", "Odin3-Play-Scope")
OMIT = {"Install optional display dependencies", "Verify the demo window without a Steam account",
        "Verify native Wayland using a private headless compositor"}
for _what in ("odin-standalone guest DLL pair", "odin-standalone Linux x86_64 steamclient.so"):
    for _verb in ("Restore", "Stage", "Upload"):
        OMIT.add(f"{_verb} cached {_what}")
HEX = re.compile(r"[0-9a-f]{64}")
BRANCH = re.compile(r"int/aurora-[A-Za-z0-9._-]+-w([1-9][0-9]*)-[A-Za-z0-9._-]+")
MAX_AGE = timedelta(hours=12)

# The x64 decomposition never substitutes for the complete runtime digest.
# Only the independently identical ARM64 test role can reuse source evidence
# when the complete x64 role alone differs and only packages changed.
# Fixed categories prevent forwarding arbitrary input names.
X64_ROLE = "steamclient-linux-x64"
ARM_TESTS_ROLE = "linux-arm64-tests"
X64_ARTIFACT = "odin3-steamclient-linux-x64"
GUEST_ARTIFACT = "odin3-steamclient-guest"
PACKAGE_ARTIFACT = "Aurora-Linux-aarch64"
PACKAGE_NAME = PACKAGE_ARTIFACT + ".tar.gz"
GUEST_NAMES = ("steamclient32.dll", "steamclient64.dll")
X64_NAME = "steamclient.so"
MAX_BINARY = 64 * 1024**2
MAX_BINARY_ZIP = 160 * 1024**2
MAX_PACKAGE_ZIP = 512 * 1024**2
MAX_PACKAGE_TAR = 768 * 1024**2
PROBE_PREFIX = "promotion-probe-"
X64_PREFLIGHT = "Admit exact x64 packages-only fresh build"
X64_BUILD = "Build fresh promotion Linux x86_64 steamclient.so"
X64_VERIFY = "Verify fresh promotion Linux x86_64 ELF headers and exports"
X64_RECEIPT = "Compare fresh x64 bytes to original verified artifact"
X64_COMPONENTS = {
    "source": ("role", "source"),
    "runner": ("ImageOS", "ImageVersion", "RUNNER_OS", "RUNNER_ARCH"),
    "config": ("RUSTFLAGS", "RUSTUP_TOOLCHAIN", "CARGO_PROFILE_RELEASE_LTO",
               "CARGO_PROFILE_RELEASE_OPT_LEVEL", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS",
               "CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "CARGO_PROFILE_TEST_DEBUG_ASSERTIONS"),
    "rust_toolchain": ("rustc", "cargo", "rustup"),
    "packages": ("packages",),
    "native_tools": ("cc", "ld"),
    "actions": ("actions",),
}


class Ineligible(Exception):
    """Expected fail-closed result; unchanged full workflow must run."""


class X64ProofUnavailable(Ineligible):
    """Only the optional fresh x64 proof is absent or unequal."""


def need(test, why):
    if not test:
        raise Ineligible(why)


def output(name, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
        stream.write(f"{name}={value}\n")


def compact(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, stderr=subprocess.DEVNULL, timeout=120).decode("utf-8").strip()


def ids(value):
    need(type(value) is int and value > 0, "missing numeric identity")
    return value


def sha256(value):
    need(isinstance(value, str) and HEX.fullmatch(value), "missing sha256")
    return value


def candidate(branch):
    match = BRANCH.fullmatch(branch or "")
    return bool(match and int(match[1]) >= 52)


def section(text, role):
    match = re.search(r"^  " + re.escape(role) + r":\n((?:(?!^  [A-Za-z0-9_-]+:).)*)", text, re.M | re.S)
    need(match, "workflow job not found")
    return match[1]


def formal(text, role):
    names = set()
    for step in re.split(r"^      - ", section(text, role), flags=re.M)[1:]:
        name = re.search(r"^(?:        )?name: (.+)$", step.split("        run:", 1)[0], re.M)
        if name:
            names.add(name[1].strip())
    need(names, "missing declared steps")
    return names


def tree():
    sha = os.environ["GITHUB_SHA"]
    need(re.fullmatch(r"[0-9a-f]{40}", sha) and command("git", "rev-parse", "HEAD") == sha, "checkout SHA differs")
    paths = [FLOW, "Cargo.lock", "rust-toolchain.toml", "packaging/odin3/decky/package-lock.json", "tools/odin3_ci_reuse.py"]
    command("git", "diff", "--exit-code", "HEAD", "--", *paths)
    # The complete tree includes vendored code, config, target lists and all test selectors.
    return {"sha": sha, "tree": command("git", "rev-parse", "HEAD^{tree}"), "workflow": FLOW}


def runtime(role):
    need(role in ROLES, "unknown job role")
    env = os.environ
    need(env.get("RUNNER_ENVIRONMENT") == "github-hosted", "runner ownership not verified")
    data = {"role": role, "source": tree()}
    for key in ("ImageOS", "ImageVersion", "RUNNER_OS", "RUNNER_ARCH"):
        need(env.get(key), "missing hosted runner identity")
        data[key] = env[key]
    for key in ("RUSTFLAGS", "RUSTUP_TOOLCHAIN", "CARGO_PROFILE_RELEASE_LTO", "CARGO_PROFILE_RELEASE_OPT_LEVEL",
                "CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "CARGO_PROFILE_TEST_DEBUG_ASSERTIONS"):
        data[key] = env.get(key)
    for binary in (("rustc", "-vV"), ("cargo", "-vV"), ("rustup", "target", "list", "--installed")):
        data[binary[0]] = command(*binary)
    if os.name == "nt":
        vswhere = Path(env["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
        vs = json.loads(command(str(vswhere), "-latest", "-products", "*", "-requires",
                                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-format", "json"))
        need(len(vs) == 1, "ambiguous MSVC")
        vc = Path(vs[0]["installationPath"]) / "VC/Tools/MSVC"
        data["msvc"] = [vs[0]["installationVersion"], sorted(p.name for p in vc.iterdir() if p.is_dir())]
        sdk = Path(env["ProgramFiles(x86)"]) / "Windows Kits/10/Include"
        data["sdk"] = sorted(p.name for p in sdk.iterdir() if p.is_dir())
        need(data["msvc"][1] and data["sdk"], "unresolved SDK")
    else:
        data["packages"] = sorted(command("dpkg-query", "-W", r"-f=${binary:Package}\t${Version}\t${Architecture}\t${db:Status-Abbrev}\n").splitlines())
        need(data["packages"], "no native dependency identity")
        data["cc"] = command("cc", "--version")
        data["ld"] = command("ld", "--version")
        if role == "linux-arm64":
            data["node"] = command("node", "--version")
            data["npm"] = command("npm", "--version")
    # Mutable action tags are not proof: compare the bytes resolved by each hosted runner.
    workflow = (ROOT / FLOW).read_text("utf-8")
    uses = set(re.findall(r"^\s+(?:- )?uses: ([-\w./]+@[-\w.]+)\s*$", section(workflow, role), re.M))
    need(uses, "no action identity")
    actions = ROOT.parent.parent / "_actions"
    resolved = {}
    for use in sorted(uses):
        path, version = use.split("@")
        owner, project = path.split("/")[:2]
        need(owner in ("actions", "Swatinem"), "unexpected action")
        base = actions / owner / project / version
        need(base.is_dir(), "resolved action missing")
        # Hash tracked distribution bytes, not mutable Git/runner metadata.
        h = hashlib.sha256()
        count = 0
        for p in sorted(base.rglob("*")):
            rel = p.relative_to(base)
            if ".git" in rel.parts:
                continue
            if p.is_symlink():
                value = ("symlink:" + os.readlink(p)).encode()
            elif p.is_file():
                value = p.read_bytes()
            else:
                continue
            h.update(rel.as_posix().encode() + b"\0" + hashlib.sha256(value).digest())
            count += 1
        need(count, "empty action")
        resolved[use] = h.hexdigest()
    data["actions"] = resolved
    return data


def x64_components(data):
    # All fields in the complete digest must be classified. A future field
    # cannot silently disappear from diagnostics; compare the raw aggregate too.
    fields = {key for keys in X64_COMPONENTS.values() for key in keys}
    need(data.get("role") == X64_ROLE and set(data) == fields,
         "incomplete x64 runtime classification")
    return {name: digest(compact({key: data[key] for key in keys}).encode())
            for name, keys in X64_COMPONENTS.items()}


def validate_x64_components(value):
    need(type(value) is dict and set(value) == set(X64_COMPONENTS),
         "missing or invalid x64 runtime component evidence")
    for h in value.values():
        sha256(h)
    return value


def local_context():
    e = os.environ
    repo = e["GITHUB_REPOSITORY"]
    need(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo), "invalid repository")
    need(e.get("GITHUB_SERVER_URL") == "https://github.com" and e.get("GITHUB_API_URL") == "https://api.github.com", "unsupported server")
    need(e["GITHUB_WORKFLOW_REF"] == f"{repo}/{FLOW}@{e['GITHUB_REF']}", "workflow ref differs")
    need(e["GITHUB_WORKFLOW_SHA"] == e["GITHUB_SHA"], "workflow revision differs from source checkout")
    need(e["GITHUB_RUN_ATTEMPT"] == "1", "rerun")
    return dict(tree(), repo=repo, repo_id=ids(int(e["GITHUB_REPOSITORY_ID"])), workflow_sha=e["GITHUB_WORKFLOW_SHA"])


def default_inputs(raw):
    # JSON booleans, numbers and absence are not interchangeable.
    return compact(json.loads(raw)) in ('{"virtual_displays":false}', '{"virtual_displays":"false"}')


def pack(context, raw_env):
    e = raw_env
    branch = e["GITHUB_REF_NAME"]
    need(e["GITHUB_EVENT_NAME"] == "workflow_dispatch" and candidate(branch) and e["GITHUB_REF"] == "refs/heads/" + branch, "not a candidate")
    need(default_inputs(e["SOURCE_INPUTS"]), "missing or different dispatch inputs")
    hashes = json.loads(e["SOURCE_RUNTIME"])
    need(set(hashes) == set(ROLES), "missing runtime")
    for h in hashes.values():
        sha256(h)
    x64 = validate_x64_components(json.loads(e["SOURCE_X64_COMPONENTS"]))
    arts = json.loads(e["SOURCE_ARTIFACTS"])
    need(set(arts) == set(ARTIFACTS), "incomplete artifact set")
    records = {}
    for name, value in arts.items():
        match = re.fullmatch(r"([1-9][0-9]*):(?:sha256:)?([0-9a-f]{64})", value)
        need(match, "missing immutable upload outputs")
        records[name] = {"id": int(match[1]), "sha256": match[2]}
    need(len({x["id"] for x in records.values()}) == len(records), "duplicate artifact IDs")
    return dict(context, schema=1, run_id=ids(int(e["GITHUB_RUN_ID"])), actor_id=ids(int(e["SOURCE_ACTOR_ID"])),
                attempt=1, event="workflow_dispatch", branch=branch, inputs={"virtual_displays": False},
                runtime=hashes, runtime_x64_components=x64, artifacts=records)


def collection(obj, key):
    values = obj[key]
    need(isinstance(values, list) and type(obj["total_count"]) is int and len(values) == obj["total_count"] <= 100, "ambiguous or truncated listing")
    return values


def stamp(value):
    instant = datetime.fromisoformat(value.replace("Z", "+00:00"))
    need(instant.tzinfo is not None, "missing timestamp zone")
    return instant


def select(runs, c, workflow_id, now):
    rows = [r for r in runs if candidate(r.get("head_branch"))]
    need(len(rows) == 1, "missing, repeated or ambiguous candidate (including failed attempts)")
    r = rows[0]
    for field in ("repository", "head_repository"):
        need(r[field]["id"] == c["repo_id"] and r[field]["full_name"] == c["repo"], "repository mismatch")
    need(r["workflow_id"] == workflow_id and r["path"] == FLOW and r["head_sha"] == c["sha"], "wrong workflow/SHA")
    need(r["event"] == "workflow_dispatch" and r["status"] == "completed" and r["conclusion"] == "success" and
         type(r["run_attempt"]) is int and r["run_attempt"] == 1, "candidate did not pass on its first attempt")
    need(timedelta(0) <= now - stamp(r["created_at"]) <= MAX_AGE, "candidate stale")
    need(ids(r["actor"]["id"]) == ids(r["triggering_actor"]["id"]), "ambiguous triggering identity")
    ids(r["id"])
    return r


def verify_jobs(jobs, run, workflow):
    for role in CHECKS:
        matches = [j for j in jobs if j["name"] == role]
        need(len(matches) == 1, "missing/duplicate required job")
        j = matches[0]
        need(j["run_id"] == run["id"] and j["head_sha"] == run["head_sha"] and j["run_attempt"] == 1 and
             j["status"] == "completed" and j["conclusion"] == "success", "required job did not succeed")
        steps = j["steps"]
        need(all(s["status"] == "completed" and s["conclusion"] in ("success", "skipped") for s in steps), "unsuccessful step")
        need(all(s["conclusion"] != "skipped" or s["name"] in OMIT or s["name"].startswith("Post ")
                 for s in steps), "unapproved skipped formal step")
        for name in formal(workflow, role) - OMIT:
            need([s["conclusion"] for s in steps if s["name"] == name] == ["success"], "missing, failed or skipped formal step: " + name)


def artifacts_by_name(items, c, run, now):
    result = {}
    for a in items:
        n = a["name"]
        if n not in ARTIFACTS + (RECEIPT,):
            continue
        w = a["workflow_run"]
        need(w["id"] == run["id"] and w["head_sha"] == c["sha"] and w["head_branch"] == run["head_branch"] and
             w["repository_id"] == c["repo_id"] == w["head_repository_id"], "artifact not owned by this run")
        need(n not in result and a["expired"] is False and stamp(a["expires_at"]) > now and type(a["size_in_bytes"]) is int and
             0 < a["size_in_bytes"] <= 3 * 1024**3, "missing, ambiguous or expired artifact")
        need(a["digest"].startswith("sha256:"), "missing archive digest")
        result[n] = {"id": ids(a["id"]), "sha256": sha256(a["digest"][7:]), "size": a["size_in_bytes"]}
    need(set(result) == set(ARTIFACTS + (RECEIPT,)) and len({a["id"] for a in result.values()}) == len(result), "incomplete immutable artifacts")
    return result


def verify_manifest(m, c, run, archives):
    for k, v in dict(c, schema=1, run_id=run["id"], actor_id=run["actor"]["id"], attempt=1, event="workflow_dispatch",
                     branch=run["head_branch"], inputs={"virtual_displays": False}).items():
        need(k in m and compact(m[k]) == compact(v), "incomplete or mismatched source identity: " + k)
    need(set(m["runtime"]) == set(ROLES) and all(sha256(h) for h in m["runtime"].values()), "invalid runtime evidence")
    validate_x64_components(m.get("runtime_x64_components"))
    expected = {n: {k: archives[n][k] for k in ("id", "sha256")} for n in ARTIFACTS}
    need(compact(m["artifacts"]) == compact(expected), "upload outputs differ from archive ID/digest")


class GitHub:
    def __init__(self, repo):
        self.root = "repos/" + repo + "/"

    def argv(self, path):
        return ["gh", "api", "--hostname", "github.com", "--method", "GET", self.root + path]

    def read(self, path):
        return json.loads(subprocess.check_output(self.argv(path), stderr=subprocess.DEVNULL, timeout=90))

    def archive(self, record, small=False, capture_limit=None):
        # Normal whole/ARM reuse still streams every archive exactly as before.
        # The new narrow input comparison may retain a bounded authenticated
        # archive in memory only; never extract or execute downloaded bytes.
        need(capture_limit is None or not small, "invalid capture mode")
        max_size = 1024 * 1024 if small else (capture_limit if capture_limit is not None else 3 * 1024**3)
        need(type(record["size"]) is int and 0 < record["size"] <= max_size, "archive exceeds cap")
        buffer = bytearray()
        total = 0
        h = hashlib.sha256()
        with subprocess.Popen(self.argv("actions/artifacts/%d/zip" % record["id"]), stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as proc:
            try:
                for chunk in iter(lambda: proc.stdout.read(1024 * 1024), b""):
                    total += len(chunk)
                    need(total <= record["size"], "archive length differs")
                    h.update(chunk)
                    if small or capture_limit is not None:
                        buffer.extend(chunk)
            except BaseException:
                proc.kill()
                raise
            need(proc.wait() == 0, "artifact unavailable")
        need(total == record["size"] and h.hexdigest() == record["sha256"], "downloaded bytes do not match upload")
        if small:
            with ZipFile(io.BytesIO(buffer)) as archive:
                entries = archive.infolist()
                need(len(entries) == 1 and entries[0].filename == "provenance.json" and entries[0].file_size <= 65536,
                     "invalid provenance envelope")
                return json.loads(archive.read(entries[0]))
        if capture_limit is not None:
            return bytes(buffer)


def inventory_for(api, c, r, now):
    rows = collection(api.read(f"actions/runs/{r['id']}/artifacts?per_page=100"), "artifacts")
    normalized = []
    for row in rows:
        if row["name"] in ARTIFACTS + (RECEIPT,) and not row.get("workflow_run"):
            # Some run-scoped lists omit the parent fields. Recover them from the original ID;
            # never infer provenance when neither authoritative endpoint supplies it.
            detail = api.read("actions/artifacts/%d" % ids(row["id"]))
            for key in ("id", "name", "digest", "size_in_bytes"):
                need(key not in row or row[key] == detail[key], "inconsistent artifact detail")
            row = detail
        normalized.append(row)
    return artifacts_by_name(normalized, c, r, now)


def main_boundary(api, c, wid, source, current_id):
    rows = collection(api.read(f"actions/workflows/{wid}/runs?event=push&head_sha={c['sha']}&per_page=100"), "workflow_runs")
    pushes = [r for r in rows if r.get("head_branch") == MAIN]
    need(len(pushes) == 1, "previous or ambiguous mainline execution")
    m = pushes[0]
    need(m["id"] == current_id and m["run_attempt"] == 1 and m["event"] == "push" and m["head_sha"] == c["sha"] and
         m["repository"]["id"] == m["head_repository"]["id"] == c["repo_id"] and
         m["repository"]["full_name"] == m["head_repository"]["full_name"] == c["repo"] and m["workflow_id"] == wid and
         m["path"] == FLOW and m["status"] == "in_progress", "mainline identity not confirmed")
    need(stamp(source["updated_at"]) <= stamp(m["created_at"]), "candidate did not finish before this push")
    return m


def source_identity(wid, source, main):
    # Immutable lookup binding: a reused run ID alone does not prove the
    # same dispatch author, source branch, workflow or current push caller.
    return dict(workflow_id=ids(wid), run_id=ids(source["id"]),
                branch=source["head_branch"], actor_id=ids(source["actor"]["id"]),
                actor_login=source["actor"]["login"],
                created_at=source["created_at"], updated_at=source["updated_at"],
                current_id=ids(main["id"]), current_actor=ids(main["actor"]["id"]),
                current_triggering_actor=ids(main["triggering_actor"]["id"]))


def trusted_actor(api, source):
    actor = source["actor"]["login"]
    need(re.fullmatch(r"[A-Za-z0-9_.-]+(?:\[bot\])?", actor), "invalid actor")
    perm = api.read("collaborators/" + actor + "/permission")
    need(ids(perm["user"]["id"]) == ids(source["actor"]["id"]) and
         perm["permission"] in ("write", "admin", "maintain"),
         "dispatch author no longer trusted")


def lookup(api, c, now, workflow, current_id):
    w = api.read("actions/workflows/linux-arm64.yml")
    need(w["path"] == FLOW and w["state"] == "active", "workflow identity missing")
    wid = ids(w["id"])
    def latest():
        rows = collection(api.read(f"actions/workflows/{wid}/runs?event=workflow_dispatch&head_sha={c['sha']}&per_page=100"), "workflow_runs")
        return select(rows, c, wid, now)
    r = latest()
    main = main_boundary(api, c, wid, r, current_id)
    rid = r["id"]
    identity = source_identity(wid, r, main)
    trusted_actor(api, r)
    jobs = collection(api.read(f"actions/runs/{rid}/attempts/1/jobs?per_page=100"), "jobs")
    verify_jobs(jobs, r, workflow)
    def inventory():
        return inventory_for(api, c, r, now)
    artifacts = inventory()
    manifest = api.archive(artifacts[RECEIPT], small=True)
    verify_manifest(manifest, c, r, artifacts)
    for name in ARTIFACTS:
        api.archive(artifacts[name])
    proof = {"run_id": rid, "source_identity": identity,
             "runtime": manifest["runtime"], "runtime_x64_components": manifest["runtime_x64_components"],
             "artifacts": {k: {"id": v["id"], "sha256": v["sha256"]} for k, v in artifacts.items()}}
    final_wid, final_source, final_artifacts = source_boundary(api, c, proof, now, current_id)
    need(final_wid == wid and final_source == r and final_artifacts == artifacts,
         "source changed during verification")
    # Preserve whole-reuse's prior contract if the extra job identity is
    # unavailable. Split reuse must prove this same unique job again.
    try:
        proof["arm_tests_job_id"] = arm_tests_job_id(jobs)
    except Ineligible:
        pass
    return proof


def arm_tests_job_id(jobs):
    matches = [j for j in jobs if j["name"] == ARM_TESTS_ROLE]
    need(len(matches) == 1, "missing/duplicate original ARM64 tests job")
    job = ids(matches[0].get("id"))
    need(sum(j.get("id") == job for j in jobs) == 1, "ambiguous original ARM64 tests job identity")
    return job


def runtime_differences(source, current, source_x64, current_x64):
    for values in (source, current):
        need(type(values) is dict and set(values) == set(ROLES), "missing runtime evidence")
        for h in values.values():
            sha256(h)
    validate_x64_components(source_x64)
    validate_x64_components(current_x64)
    roles = [role for role in ROLES if source[role] != current[role]]
    components = [name for name in X64_COMPONENTS if source_x64[name] != current_x64[name]]
    return roles, components


def reject_runtime(roles, components):
    # Only constant role/category names, never values, hashes, env keys
    # or package/action payloads.
    why = "resolved runtime/target/config differs; roles=" + (",".join(roles) or "none")
    if X64_ROLE in roles or components:
        why += "; x64 components=" + (",".join(components) or "unresolved")
    raise Ineligible(why)


def same_runtime(source, current, source_x64, current_x64):
    roles, components = runtime_differences(source, current, source_x64, current_x64)
    if roles or components:
        reject_runtime(roles, components)


def promotion_kind(source, current, source_x64, current_x64):
    roles, components = runtime_differences(source, current, source_x64, current_x64)
    if not roles and not components:
        return "whole"
    # Explicit allowlist, not simply equality of the ARM tests digest:
    # unresolved aggregate, sidecar-only mismatch, another component/role
    # or incomplete runtime evidence must all retain the full fallback.
    if roles == [X64_ROLE] and components == ["packages"]:
        return "arm-tests"
    reject_runtime(roles, components)


def independent_arm_tests(workflow):
    body = section(workflow, ARM_TESTS_ROLE)
    need(re.findall(r"(?m)^    needs: (.+)$", body) == ["[promotion-decision]"],
         "ARM64 tests no longer independent of production roles")
    # Bracket/dynamic references and unknown action syntax are deliberately
    # not inferred to be independent. The current role uses only the
    # repository checkout and its own Rust cache, not production artifacts.
    need(set(re.findall(r"\bneeds\s*(?:\.\s*([A-Za-z0-9_-]+)|\[)", body)) == {"promotion-decision"},
         "ARM64 tests reference another job")
    uses = re.findall(r"(?m)^\s+(?:- )?uses:\s*(.+)$", body)
    need(sorted(uses) == ["Swatinem/rust-cache@v2", "actions/checkout@v7"],
         "unreviewed ARM64 tests action/dependency")
    need(not re.search(r"odin3-steamclient-linux-x64|steamclient-x64\.sha256|actions/artifacts|download-artifact", body, re.I),
         "ARM64 tests reference a production artifact")


def reverify_source(api, c, p, r, artifacts, wid, current_id, independent=False):
    # The lookup already verified immutable archive bytes. Recheck formal
    # source jobs, the actual signed manifest, runtime and the complete
    # authority/identity/inventory boundary before ANY reuse decision.
    workflow = (ROOT / FLOW).read_text("utf-8")
    if independent:
        independent_arm_tests(workflow)
    rid = r["id"]
    jobs = collection(api.read(f"actions/runs/{rid}/attempts/1/jobs?per_page=100"), "jobs")
    verify_jobs(jobs, r, workflow)
    job = None
    if independent:
        job = arm_tests_job_id(jobs)
        need(job == ids(p.get("arm_tests_job_id")), "original ARM64 tests job changed before promotion")
    manifest = api.archive(artifacts[RECEIPT], small=True)
    verify_manifest(manifest, c, r, artifacts)
    need(manifest["runtime"] == p["runtime"] and
         manifest["runtime_x64_components"] == p["runtime_x64_components"],
         "source runtime evidence changed before promotion")
    final_boundary(api, c, p, wid, r, artifacts, current_id)
    return job


def final_boundary(api, c, p, wid, source, artifacts, current_id):
    final_wid, final_source, final_artifacts = source_boundary(
        api, c, p, datetime.now(timezone.utc), current_id)
    need(final_wid == wid and final_source == source and final_artifacts == artifacts,
         "source changed during final verification")
    need(local_context() == c, "checkout changed during final verification")


def reverify_arm_tests(api, c, p, r, artifacts, wid, current_id):
    return reverify_source(api, c, p, r, artifacts, wid, current_id, independent=True)


def archive_members(data, expected):
    # Exact flat members, no ambiguous copies, links, aliases, encryption,
    # nested location or unbounded decompression. Input bytes already passed
    # the original authoritative archive ID/length/SHA check.
    with ZipFile(io.BytesIO(data)) as archive:
        entries = archive.infolist()
        need(len(entries) == len(expected) and {e.filename for e in entries} == set(expected),
             "unexpected or duplicate input archive members")
        result = {}
        for entry in entries:
            limit = expected[entry.filename]
            file_type = stat.S_IFMT(entry.external_attr >> 16)
            need(not entry.is_dir() and file_type in (0, stat.S_IFREG) and not entry.flag_bits & 1
                 and 0 < entry.file_size <= limit, "invalid input archive member")
            with archive.open(entry) as stream:
                raw = stream.read(limit + 1)
                need(len(raw) == entry.file_size and not stream.read(1), "input member size differs")
            result[entry.filename] = raw
        return result


def exact_hash_file(members, sidecar, names):
    expected = "".join(f"{digest(members[name])}  {name}\n" for name in names).encode("ascii")
    need(members[sidecar] == expected, "inner digest manifest differs from actual bytes")


def original_x64(api, archives):
    payload = api.archive(archives[X64_ARTIFACT], capture_limit=MAX_BINARY_ZIP)
    members = archive_members(payload, {X64_NAME: MAX_BINARY, "steamclient-x64.sha256": 256})
    exact_hash_file(members, "steamclient-x64.sha256", (X64_NAME,))
    return members[X64_NAME]


def original_guest(api, archives):
    payload = api.archive(archives[GUEST_ARTIFACT], capture_limit=MAX_BINARY_ZIP)
    members = archive_members(payload, dict.fromkeys(GUEST_NAMES, MAX_BINARY) | {"guest-pair.sha256": 512})
    exact_hash_file(members, "guest-pair.sha256", GUEST_NAMES)
    need(members[GUEST_NAMES[0]] != members[GUEST_NAMES[1]], "guest pair not distinct")
    return {name: members[name] for name in GUEST_NAMES}


def package_input_members(api, archives):
    # Actual signed package is a ZIP containing the generated tar.gz plus
    # its own sha256sum. Read bounded bytes in memory only. The original
    # candidate's existing Verify native binaries/package still must pass.
    payload = api.archive(archives[PACKAGE_ARTIFACT], capture_limit=MAX_PACKAGE_ZIP)
    members = archive_members(payload, {PACKAGE_NAME: MAX_PACKAGE_ZIP, PACKAGE_NAME + ".sha256": 512})
    exact_hash_file(members, PACKAGE_NAME + ".sha256", (PACKAGE_NAME,))
    with gzip.GzipFile(fileobj=io.BytesIO(members[PACKAGE_NAME]), mode="rb") as stream:
        data = stream.read(MAX_PACKAGE_TAR + 1)
        need(0 < len(data) <= MAX_PACKAGE_TAR and not stream.read(1), "expanded package exceeds cap")
    root = PACKAGE_ARTIFACT + "/"
    wanted = {root + name: name for name in GUEST_NAMES}
    wanted[root + "libexec/steamclient/x86_64/steamclient.so"] = X64_NAME
    selected = {}
    seen = set()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        for entry in archive:
            name = entry.name
            need(len(seen) < 8192 and isinstance(name, str) and len(name) <= 1024
                 and (name == PACKAGE_ARTIFACT or name.startswith(root))
                 and not any(part in ("", ".", "..") for part in name.split("/"))
                 and "\\" not in name and "\0" not in name and name not in seen,
                 "ambiguous package member")
            seen.add(name)
            need((entry.isfile() or entry.isdir()) and not entry.issparse(),
                 "unexpected package member type")
            if name in wanted:
                need(entry.isfile() and 0 < entry.size <= MAX_BINARY, "invalid packaged input")
                stream = archive.extractfile(entry)  # file-like object; never disk extraction
                need(stream is not None, "missing packaged input bytes")
                with stream:
                    raw = stream.read(MAX_BINARY + 1)
                need(len(raw) == entry.size, "packaged input length differs")
                selected[wanted[name]] = raw
        # No concatenated second archive or nonzero trailer beyond the
        # canonical tar member boundary. This is not a disk extraction.
        need(archive.offset <= len(data) and not any(memoryview(data)[archive.offset:]),
             "ambiguous package tail")
    need(set(selected) == {X64_NAME, *GUEST_NAMES}, "missing exact packaged input members")
    return selected


def exact_package_inputs(api, artifacts, fresh):
    original = original_x64(api, artifacts)
    guest = original_guest(api, artifacts)
    packaged = package_input_members(api, artifacts)
    # Probe already compared raw fresh bytes, independently compare exact
    # original raw inputs to real package members (not artifact filenames).
    need(packaged[X64_NAME] == original and all(packaged[n] == guest[n] for n in GUEST_NAMES),
         "signed package input bytes differ")
    if fresh["size"] != len(original) or fresh["sha256"] != digest(original):
        raise X64ProofUnavailable("fresh x64 bytes differ")


def effective_main():
    need(os.environ["GITHUB_EVENT_NAME"] == "push"
         and os.environ["GITHUB_REF"] == "refs/heads/" + MAIN
         and os.environ.get("GITHUB_RUN_ATTEMPT") == "1",
         "not a first-attempt mainline push")


def source_boundary(api, c, p, now, current_id):
    meta = api.read("actions/workflows/linux-arm64.yml")
    wid = ids(meta["id"])
    need(meta["path"] == FLOW and meta["state"] == "active", "changed workflow")
    source = select(collection(api.read(f"actions/workflows/{wid}/runs?event=workflow_dispatch&head_sha={c['sha']}&per_page=100"),
                               "workflow_runs"), c, wid, now)
    main = main_boundary(api, c, wid, source, current_id)
    need(source["id"] == p["run_id"] and
         compact(source_identity(wid, source, main)) == compact(p["source_identity"]),
         "source or caller changed before final verification")
    artifacts = inventory_for(api, c, source, now)
    need({n: {k: v[k] for k in ("id", "sha256")} for n, v in artifacts.items()} == p["artifacts"],
         "artifact changed before final verification")
    # Make the authorization read the final remote check, even if the
    # immutable inventory still matches the original lookup.
    trusted_actor(api, source)
    return wid, source, artifacts


def fresh_context(c, p, current, components, current_id):
    # All four probe roles must already be known. Only the original one
    # packages-only split classification is eligible to build or compare.
    need(promotion_kind(p["runtime"], current, p["runtime_x64_components"], components) == "arm-tests",
         "not exact x64 packages-only difference")
    return dict(c, schema=1, current_id=ids(current_id), attempt=1, source_id=ids(p["run_id"]),
                runtime=current, x64_components=components,
                source_x64=p["artifacts"][X64_ARTIFACT])


def local_fresh_bytes():
    # Fixed output of the actual verified fresh build step, never a cache
    # path selected by source metadata or downloaded archive contents.
    path = ROOT / "dist-linux-x64" / X64_NAME
    need(not path.parent.is_symlink() and path.is_file() and not path.is_symlink()
         and 0 < path.stat().st_size <= MAX_BINARY,
         "fresh x64 output missing")
    with path.open("rb") as stream:
        result = stream.read(MAX_BINARY + 1)
    need(0 < len(result) <= MAX_BINARY and len(result) == path.stat().st_size,
         "fresh x64 output size differs")
    sidecar = path.with_name("steamclient-x64.sha256")
    need(sidecar.is_file() and not sidecar.is_symlink() and sidecar.stat().st_size <= 256,
         "fresh x64 verified digest absent")
    exact_hash_file({X64_NAME: result, "steamclient-x64.sha256": sidecar.read_bytes()},
                    "steamclient-x64.sha256", (X64_NAME,))
    return result


def current_probe_jobs(api, c, current_id, workflow):
    rows = collection(api.read(f"actions/runs/{current_id}/attempts/1/jobs?per_page=100"), "jobs")
    result = {}
    x64_missing = False
    x64_steps = (X64_PREFLIGHT, X64_BUILD, X64_VERIFY, X64_RECEIPT)
    for role in ROLES:
        label = PROBE_PREFIX + role
        matches = [j for j in rows if j["name"] == label]
        need(len(matches) == 1, "missing/duplicate current probe")
        job = matches[0]
        job_id = ids(job.get("id"))
        need(sum(j.get("id") == job_id for j in rows) == 1 and job["run_id"] == current_id
             and job["head_sha"] == c["sha"] and job["run_attempt"] == 1 and
             job["status"] == "completed" and job["conclusion"] == "success",
             "current probe not successful on this attempt")
        steps = job["steps"]
        optional = set(x64_steps) if role == X64_ROLE else set()
        need(all(s["status"] == "completed" and s["conclusion"] in ("success", "skipped")
                 for s in steps if s["name"] not in optional),
             "unsuccessful current probe step")
        for name in formal(workflow, label) - optional:
            need([s["conclusion"] for s in steps if s["name"] == name] == ["success"],
                 "missing successful named current probe step")
        for name in optional:
            matches = [s for s in steps if s["name"] == name]
            need(len(matches) <= 1, "ambiguous fresh x64 proof step")
            if not matches or matches[0]["status"] != "completed" or matches[0]["conclusion"] != "success":
                x64_missing = True
        result[role] = job_id
    # Production jobs must not have started: this branch reuses the entire
    # original guest pair, not a different candidate produced on this push.
    for job in rows:
        if job["name"] in CHECKS:
            need(job["status"] in ("queued", "waiting", "requested", "pending")
                 and job.get("started_at") is None and not job.get("steps"),
                 "production role already started")
    if x64_missing:
        # Evaluate every other probe and production boundary first. Only
        # missing optional x64-specific named steps admit ARM-only fallback.
        raise X64ProofUnavailable("fresh build/validation/comparison not proven")
    return result


def reverify_byte_reuse(api, c, p, current, components, receipt, current_id, workflow):
    expected = fresh_context(c, p, current, components, current_id)
    need(type(receipt) is dict and set(receipt) == set(expected) | {"sha256", "size"} and
         all(compact(receipt[k]) == compact(v) for k, v in expected.items()),
         "fresh receipt not bound to this run and source")
    sha256(receipt["sha256"])
    need(type(receipt["size"]) is int and 0 < receipt["size"] <= MAX_BINARY, "invalid fresh member length")
    now = datetime.now(timezone.utc)
    wid, source, artifacts = source_boundary(api, c, p, now, current_id)
    current_jobs = current_probe_jobs(api, c, current_id, workflow)
    # Original complete proof, not the new fresh artifact, remains the
    # release. Repeat every original formal job/manifest and archive digest.
    reverify_arm_tests(api, c, p, source, artifacts, wid, current_id)
    fresh_mismatch = False
    try:
        exact_package_inputs(api, artifacts, receipt)
    except X64ProofUnavailable:
        fresh_mismatch = True
    for name in ARTIFACTS:
        if name not in (X64_ARTIFACT, GUEST_ARTIFACT, PACKAGE_ARTIFACT):
            api.archive(artifacts[name])
    need(current_probe_jobs(api, c, current_id, workflow) == current_jobs, "current probe jobs changed")
    final_boundary(api, c, p, wid, source, artifacts, current_id)
    if fresh_mismatch:
        raise X64ProofUnavailable("fresh x64 bytes differ")
    return source, artifacts


def main(argv):
    mode = argv[0]
    if mode == "eligible":
        e = os.environ
        if (e["GITHUB_EVENT_NAME"] == "workflow_dispatch" and e["GITHUB_RUN_ATTEMPT"] == "1" and
                candidate(e["GITHUB_REF_NAME"]) and e["GITHUB_REF"] == "refs/heads/" + e["GITHUB_REF_NAME"] and
                default_inputs(e["SOURCE_INPUTS"])):
            output("eligible", "true")
        return
    if mode == "runtime":
        if os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch":
            need(candidate(os.environ["GITHUB_REF_NAME"]), "not a candidate")
        data = runtime(argv[1])
        if argv[1] == X64_ROLE:
            output("x64_components", compact(x64_components(data)))
        output("identity", digest(compact(data).encode()))
        return
    c = local_context()
    if mode == "record":
        data = pack(c, os.environ)
        (Path(os.environ["RUNNER_TEMP"]) / "provenance.json").write_text(compact(data), encoding="utf-8")
        output("recorded", "true")
    elif mode in ("x64-preflight", "x64-receipt"):
        effective_main()
        p = json.loads(os.environ["SOURCE_PROOF"])
        runtime_data = json.loads(os.environ["CURRENT_RUNTIME"])
        components = json.loads(os.environ["CURRENT_X64_COMPONENTS"])
        current_id = ids(int(os.environ["GITHUB_RUN_ID"]))
        receipt = fresh_context(c, p, runtime_data, components, current_id)
        if mode == "x64-preflight":
            output("build", "true")
            return
        api = GitHub(c["repo"])
        _, source, artifacts = source_boundary(api, c, p, datetime.now(timezone.utc), current_id)
        fresh = local_fresh_bytes()
        need(fresh == original_x64(api, artifacts), "fresh x64 raw bytes are not identical")
        _, final_source, final_artifacts = source_boundary(api, c, p, datetime.now(timezone.utc), current_id)
        need(final_source == source and final_artifacts == artifacts and local_context() == c, "source changed during fresh input comparison")
        receipt.update(sha256=digest(fresh), size=len(fresh))
        output("byte_receipt", compact(receipt))
    elif mode == "lookup":
        need(os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/" + MAIN, "not a mainline push")
        proof = lookup(GitHub(c["repo"]), c, datetime.now(timezone.utc), (ROOT / FLOW).read_text("utf-8"), ids(int(os.environ["GITHUB_RUN_ID"])))
        output("proof", compact(proof))
    elif mode == "decide":
        need(os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/" + MAIN, "not a mainline push")
        p = json.loads(os.environ["SOURCE_PROOF"])
        now = json.loads(os.environ["CURRENT_RUNTIME"])
        components = json.loads(os.environ["CURRENT_X64_COMPONENTS"])
        kind = promotion_kind(p["runtime"], now, p.get("runtime_x64_components"), components)
        # The original proof is not a permission lease. Every path needs
        # the current first-attempt push and exact authorized source again.
        effective_main()
        api = GitHub(c["repo"])
        current_id = ids(int(os.environ["GITHUB_RUN_ID"]))
        wid, r, artifacts = source_boundary(api, c, p, datetime.now(timezone.utc), current_id)
        url = f"https://github.com/{c['repo']}/actions/runs/{r['id']}"
        if kind == "arm-tests" and os.environ.get("CURRENT_X64_BYTE_RECEIPT"):
            try:
                verified, verified_artifacts = reverify_byte_reuse(
                    api, c, p, now, components, json.loads(os.environ["CURRENT_X64_BYTE_RECEIPT"]),
                    current_id, (ROOT / FLOW).read_text("utf-8"))
                need(verified == r and verified_artifacts == artifacts, "source changed before final decision")
                kind = "x64-byte"
            except X64ProofUnavailable:
                # A specifically unavailable fresh x64 proof is NOT an
                # authorization/source/API/integrity exception. ARM tests
                # must still independently reverify the common boundary.
                print("::notice::Fresh x64 byte reuse unavailable; normal production roles remain enabled")
        if kind == "arm-tests":
            job = reverify_arm_tests(api, c, p, r, artifacts, wid, current_id)
            lines = [f"**Verified original independent ARM64 tests**: [run {r['id']}, attempt 1]({url}), "
                     f"[linux-arm64-tests job {job}]({url}/job/{job})",
                     f"Commit: {c['sha']}; tree: {c['tree']}",
                     "All four probes present; only steamclient-linux-x64 packages differ. "
                     "Production roles and artifact validation run normally; no production artifacts are reused."]
            final_boundary(api, c, p, wid, r, artifacts, current_id)
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
                stream.write("\n".join(lines) + "\n")
            # Independent decision only, emitted after every required check
            # and Summary succeeds. Never grant the whole-reuse output.
            output("reuse_arm_tests", "true")
            return
        if kind == "whole":
            reverify_source(api, c, p, r, artifacts, wid, current_id)
        lines = [f"**Verified original ARM64 artifacts**: [run {r['id']}, attempt 1]({url})", f"Commit: {c['sha']}; tree: {c['tree']}", ""]
        if kind == "x64-byte":
            lines.append("Fresh independently built and verified x64 steamclient.so is byte-identical to the original signed input and packaged member. Original guest DLL pair also matches the original signed package exactly; no rebuilt guest output is substituted.")
        for name, a in sorted(artifacts.items()):
            lines.append(f"- [{name}, artifact {a['id']}]({url}/artifacts/{a['id']}) SHA-256: {a['sha256']}")
        final_boundary(api, c, p, wid, r, artifacts, current_id)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            stream.write("\n".join(lines) + "\n")
        output("reuse", "true")
    else:
        raise ValueError("unknown mode")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Exception as err:
        # Unknown/missing evidence is a miss. Never print API payloads or credentials.
        why = str(err) if isinstance(err, Ineligible) else type(err).__name__
        print("::notice::Promotion unavailable; full ARM64 CI remains enabled: " + why)
