#!/usr/bin/env python3
"""Read-only promotion proof. Nothing downloaded is executed or extracted."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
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

    def archive(self, record, small=False):
        max_size = 1024 * 1024 if small else 3 * 1024**3
        need(record["size"] <= max_size, "archive exceeds cap")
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
                    if small:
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
         m["repository"]["id"] == m["head_repository"]["id"] == c["repo_id"] and m["workflow_id"] == wid and
         m["path"] == FLOW and m["status"] == "in_progress", "mainline identity not confirmed")
    need(stamp(source["updated_at"]) <= stamp(m["created_at"]), "candidate did not finish before this push")


def lookup(api, c, now, workflow, current_id):
    w = api.read("actions/workflows/linux-arm64.yml")
    need(w["path"] == FLOW and w["state"] == "active", "workflow identity missing")
    wid = ids(w["id"])
    def latest():
        rows = collection(api.read(f"actions/workflows/{wid}/runs?event=workflow_dispatch&head_sha={c['sha']}&per_page=100"), "workflow_runs")
        return select(rows, c, wid, now)
    r = latest()
    main_boundary(api, c, wid, r, current_id)
    rid = r["id"]
    actor = r["actor"]["login"]
    need(re.fullmatch(r"[A-Za-z0-9_.-]+(?:\[bot\])?", actor), "invalid actor")
    perm = api.read("collaborators/" + actor + "/permission")
    need(perm["user"]["id"] == r["actor"]["id"] and perm["permission"] in ("write", "admin", "maintain"), "dispatch author not trusted")
    jobs = collection(api.read(f"actions/runs/{rid}/attempts/1/jobs?per_page=100"), "jobs")
    verify_jobs(jobs, r, workflow)
    def inventory():
        return inventory_for(api, c, r, now)
    artifacts = inventory()
    manifest = api.archive(artifacts[RECEIPT], small=True)
    verify_manifest(manifest, c, r, artifacts)
    for name in ARTIFACTS:
        api.archive(artifacts[name])
    need(latest()["id"] == rid and inventory() == artifacts, "source changed during verification")
    proof = {"run_id": rid, "runtime": manifest["runtime"], "runtime_x64_components": manifest["runtime_x64_components"],
             "artifacts": {k: {"id": v["id"], "sha256": v["sha256"]} for k, v in artifacts.items()}}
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


def reverify_arm_tests(api, c, p, r, artifacts, wid, current_id):
    # The source lookup already checked all role steps and all original
    # archive bytes. Independently reverify source jobs, the exact test job,
    # the immutable manifest and refreshed inventory before publishing.
    workflow = (ROOT / FLOW).read_text("utf-8")
    independent_arm_tests(workflow)
    rid = r["id"]
    jobs = collection(api.read(f"actions/runs/{rid}/attempts/1/jobs?per_page=100"), "jobs")
    verify_jobs(jobs, r, workflow)
    job = arm_tests_job_id(jobs)
    need(job == ids(p.get("arm_tests_job_id")), "original ARM64 tests job changed before promotion")
    manifest = api.archive(artifacts[RECEIPT], small=True)
    verify_manifest(manifest, c, r, artifacts)
    need(manifest["runtime"] == p["runtime"] and
         manifest["runtime_x64_components"] == p["runtime_x64_components"],
         "source runtime evidence changed before promotion")
    # Re-evaluate time and the mainline/candidate boundary after these extra
    # read-only checks; expired/replaced inventory is never reusable.
    stamp_now = datetime.now(timezone.utc)
    latest = select(collection(api.read(f"actions/workflows/{wid}/runs?event=workflow_dispatch&head_sha={c['sha']}&per_page=100"),
                               "workflow_runs"), c, wid, stamp_now)
    need(latest == r, "source changed during final ARM64 test verification")
    main_boundary(api, c, wid, latest, current_id)
    need(inventory_for(api, c, latest, datetime.now(timezone.utc)) == artifacts,
         "artifact changed during final ARM64 test verification")
    need(timedelta(0) <= datetime.now(timezone.utc) - stamp(latest["created_at"]) <= MAX_AGE,
         "candidate stale during final ARM64 test verification")
    need(local_context() == c, "checkout changed during final ARM64 test verification")
    return job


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
    elif mode == "lookup":
        need(os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/" + MAIN, "not a mainline push")
        proof = lookup(GitHub(c["repo"]), c, datetime.now(timezone.utc), (ROOT / FLOW).read_text("utf-8"), ids(int(os.environ["GITHUB_RUN_ID"])))
        output("proof", compact(proof))
    elif mode == "decide":
        need(os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/" + MAIN, "not a mainline push")
        p = json.loads(os.environ["SOURCE_PROOF"])
        now = json.loads(os.environ["CURRENT_RUNTIME"])
        kind = promotion_kind(p["runtime"], now, p.get("runtime_x64_components"),
                              json.loads(os.environ["CURRENT_X64_COMPONENTS"]))
        # At the final gate recheck the same run/attempt and expiry, after the runner probes.
        api = GitHub(c["repo"])
        meta = api.read("actions/workflows/linux-arm64.yml")
        wid = ids(meta["id"])
        need(meta["path"] == FLOW and meta["state"] == "active", "changed workflow")
        stamp_now = datetime.now(timezone.utc)
        r = select(collection(api.read(f"actions/workflows/{wid}/runs?event=workflow_dispatch&head_sha={c['sha']}&per_page=100"), "workflow_runs"), c, wid, stamp_now)
        current_id = ids(int(os.environ["GITHUB_RUN_ID"]))
        main_boundary(api, c, wid, r, current_id)
        need(r["id"] == p["run_id"], "source changed before promotion")
        artifacts = inventory_for(api, c, r, stamp_now)
        need({n: {k: v[k] for k in ("id", "sha256")} for n, v in artifacts.items()} == p["artifacts"], "artifact changed before promotion")
        url = f"https://github.com/{c['repo']}/actions/runs/{r['id']}"
        if kind == "arm-tests":
            job = reverify_arm_tests(api, c, p, r, artifacts, wid, current_id)
            lines = [f"**Verified original independent ARM64 tests**: [run {r['id']}, attempt 1]({url}), "
                     f"[linux-arm64-tests job {job}]({url}/job/{job})",
                     f"Commit: {c['sha']}; tree: {c['tree']}",
                     "All four probes present; only steamclient-linux-x64 packages differ. "
                     "Production roles and artifact validation run normally; no production artifacts are reused."]
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
                stream.write("\n".join(lines) + "\n")
            # Independent decision only, emitted after every required check
            # and Summary succeeds. Never grant the whole-reuse output.
            output("reuse_arm_tests", "true")
            return
        lines = [f"**Verified original ARM64 artifacts**: [run {r['id']}, attempt 1]({url})", f"Commit: {c['sha']}; tree: {c['tree']}", ""]
        for name, a in sorted(artifacts.items()):
            lines.append(f"- [{name}, artifact {a['id']}]({url}/artifacts/{a['id']}) SHA-256: {a['sha256']}")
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
