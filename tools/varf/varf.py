#!/usr/bin/env python3
"""VARF (VartaDB Automated Validation & Reliability Framework) — Stage B (T01) Runner.

Separate test-control plane CLI for VartaDB. Never imports or modifies production
database runtime state, rejects production targets and unsafe paths, executes each
case in an isolated temporary directory, and emits SHA-256 verified evidence manifests.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import hashlib
import json
import os
import pathlib
import platform
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.parse
from typing import Any

try:
    import resource
except ImportError:  # Windows
    resource = None  # type: ignore[assignment]

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
SCHEMA_VERSION = 1
ALLOWED_STATUSES = {"PASS", "FAIL", "BLOCKED", "NOT_RUN", "NOT_APPLICABLE"}
SUPPORTED_PROFILES = {"memory", "disk"}

REQUIRED_RECORD_FIELDS = (
    "schema_version",
    "requirements",
    "test_id",
    "case_id",
    "git_commit",
    "git_dirty",
    "source_tree_sha256",
    "tool_versions",
    "os",
    "hardware",
    "profile",
    "feature_flags",
    "seed",
    "fixture_sha256",
    "command",
    "started_utc",
    "duration_ms",
    "exit_code",
    "expected",
    "actual",
    "status",
    "metrics",
    "artifact_paths",
    "limitations",
    "reviewer_identity",
    "reviewer_status",
)

ALLOWED_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})

FIXTURE_INPUTS = (
    ROOT / "docs" / "spec" / "vql_p1_fixtures.vql",
    ROOT / "docs" / "spec" / "vartaql-v0.4" / "VartaQL_Conformance_Test_Suite.md",
)


@dataclasses.dataclass(frozen=True)
class VarfCase:
    case_id: str
    test_id: str
    suite: str
    requirements: list[str]
    command: list[str]
    expected: str
    mandatory: bool = True


CASES: tuple[VarfCase, ...] = (
    VarfCase(
        case_id="VARF-SMOKE-FMT",
        test_id="VF-001",
        suite="smoke",
        requirements=["S01", "T01", "T02"],
        command=["cargo", "fmt", "--all", "--", "--check"],
        expected="Workspace Rust formatting passes with exit code 0",
    ),
    VarfCase(
        case_id="VARF-SMOKE-GOV",
        test_id="VF-030",
        suite="smoke",
        requirements=["S11", "VQL15", "T01"],
        command=["python3", "scripts/validate_governance.py", "--ci"],
        expected="Governance and validation manifest checks pass with exit code 0",
    ),
    VarfCase(
        case_id="VARF-SMOKE-TYPES-VQL",
        test_id="VF-002",
        suite="smoke",
        requirements=["VQL03", "VQL04", "L01-24"],
        command=["cargo", "test", "-p", "varta-types", "-p", "varta-vql"],
        expected="varta-types (13) and varta-vql (16) suites pass with 0 failures",
    ),
    VarfCase(
        case_id="VARF-SMOKE-PROFILE",
        test_id="VF-032",
        suite="smoke",
        requirements=["T01", "OD-09"],
        command=[
            sys.executable,
            "-c",
            (
                "import os, sys; "
                "p = os.environ.get('VARF_PROFILE'); "
                "tmp = os.environ.get('VARF_CASE_TMPDIR', ''); "
                "assert p in ('memory', 'disk'), f'invalid profile {p!r}'; "
                "assert tmp and os.path.isdir(tmp), f'missing isolated tmp {tmp!r}'; "
                "print(f'verified profile={p} tmp={tmp}')"
            ),
        ],
        expected="Selected VARF profile and isolated temp directory are wired and verified",
    ),
    VarfCase(
        case_id="VARF-CORR-SQL",
        test_id="VF-005",
        suite="correctness",
        requirements=["S03", "VQL08", "SQLC01-04", "SQL-01-07"],
        command=["cargo", "test", "-p", "varta-core", "--test", "s03_sql_conformance"],
        expected="SQL conformance integration suite passes with 0 failures",
    ),
    VarfCase(
        case_id="VARF-CORR-SQL-UNIT",
        test_id="VF-029",
        suite="correctness",
        requirements=["SQLC01-04", "VF-029", "DEFECT-STUDIO-001"],
        command=["cargo", "test", "-p", "varta-sql", "--lib"],
        expected="SQL parser/lexer unit and property suites pass with 0 failures",
    ),
    VarfCase(
        case_id="VARF-CORR-IR-QUERY",
        test_id="VF-004",
        suite="correctness",
        requirements=["S04", "VQL05-07", "VQL12", "LS01-10"],
        command=["cargo", "test", "-p", "varta-ir", "-p", "varta-query"],
        expected="Shared IR and query planner/executor/conformance suites pass with 0 failures",
    ),
    VarfCase(
        case_id="VARF-CORR-TXN-MVCC",
        test_id="VF-009",
        suite="correctness",
        requirements=["M2", "VQL10", "VQL14", "VL26-030"],
        command=["cargo", "test", "-p", "varta-txn", "-p", "varta-core", "--test", "vql14_concurrency_and_recovery"],
        expected="MVCC transaction coordinator and 8-writer GroupCommit recovery suites pass",
    ),
    VarfCase(
        case_id="VARF-CORR-SECURITY-POLICY",
        test_id="VF-015",
        suite="correctness",
        requirements=["S05", "VQL11", "VQL14", "LS06", "LS13", "VL26-021-022"],
        command=["cargo", "test", "-p", "varta-core", "--test", "vql11_protected_policy"],
        expected="Protected data policy and mid-session privilege revocation suites pass",
    ),
    VarfCase(
        case_id="VARF-CORR-CLI",
        test_id="VF-028",
        suite="correctness",
        requirements=["S10", "VQL13", "CLI01-10", "VL26-028"],
        command=["cargo", "test", "-p", "varta-cli"],
        expected="CLI argument, dialect negotiation, and canonical formatter suites pass",
    ),
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def compute_fixture_digest() -> str:
    h = hashlib.sha256()
    for p in FIXTURE_INPUTS:
        if p.is_file():
            h.update(p.name.encode("utf-8"))
            h.update(p.read_bytes())
    return h.hexdigest()


def validate_safety_target(target: str | None) -> None:
    """Explicit allowlist check: only loopback HTTP(S) or temp paths are permitted (OD-09)."""
    if not target:
        return
    raw = target.strip()
    parsed = urllib.parse.urlparse(raw)
    if parsed.scheme in ("http", "https"):
        host = (parsed.hostname or "").lower()
        if host not in ALLOWED_LOOPBACK_HOSTS:
            raise ValueError(f"target host {host!r} not in isolated loopback allowlist {sorted(ALLOWED_LOOPBACK_HOSTS)}")
        return
    if parsed.scheme == "file" or not parsed.scheme:
        path_str = parsed.path if parsed.scheme == "file" else raw
        resolved = pathlib.Path(path_str).resolve()
        temp_root = pathlib.Path(tempfile.gettempdir()).resolve()
        varf_art_root = (ROOT / "artifacts" / "varf").resolve()
        if not (
            str(resolved).startswith(str(temp_root) + os.sep)
            or resolved == temp_root
            or str(resolved).startswith(str(varf_art_root) + os.sep)
        ):
            raise ValueError(f"target path {resolved} is outside isolated temp/varf allowlist")
        return
    raise ValueError(f"unsupported/unsafe target scheme {parsed.scheme!r} in {target!r}")


def validate_safe_out_dir(out_dir: pathlib.Path) -> pathlib.Path:
    """Only allow output under temp dir or `<repo>/artifacts/varf/` (OD-09)."""
    resolved = out_dir.resolve()
    temp_root = pathlib.Path(tempfile.gettempdir()).resolve()
    varf_art_root = (ROOT / "artifacts" / "varf").resolve()
    in_temp = resolved == temp_root or str(resolved).startswith(str(temp_root) + os.sep)
    in_art = resolved == varf_art_root or str(resolved).startswith(str(varf_art_root) + os.sep)
    if not (in_temp or in_art):
        raise ValueError(f"output directory {resolved} must be inside temp dir or {varf_art_root}")
    return resolved


def compute_source_tree_sha256() -> str:
    """Deterministic fingerprint of tracked files + uncommitted diff (OD-07/OD-09)."""
    h = hashlib.sha256()
    tracked = subprocess.check_output(["git", "ls-files"], cwd=ROOT, text=True).splitlines()
    for rel in sorted(tracked):
        p = ROOT / rel
        if p.is_file():
            h.update(rel.encode("utf-8"))
            h.update(b"\0")
            h.update(p.read_bytes())
    return h.hexdigest()


def collect_build_artifact_hashes() -> dict[str, str]:
    """Hashes compiled vartadb binaries if present on disk without mutating builds."""
    out: dict[str, str] = {}
    for rel in ("target/debug/vartadb", "target/release/vartadb", "target/debug/vartadb.exe", "target/release/vartadb.exe"):
        p = ROOT / rel
        if p.is_file():
            out[rel] = sha256_file(p)
    return out


def capture_git_info() -> tuple[str, bool]:
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--short"], cwd=ROOT, text=True).strip())
    return commit, dirty


def capture_tool_versions() -> dict[str, str]:
    rustc_v = subprocess.check_output(["rustc", "--version"], cwd=ROOT, text=True).strip()
    cargo_v = subprocess.check_output(["cargo", "--version"], cwd=ROOT, text=True).strip()
    return {
        "rustc": rustc_v,
        "cargo": cargo_v,
        "python3": platform.python_version(),
    }


def select_cases(suite: str, case_filter: str | None) -> list[VarfCase]:
    if suite == "smoke":
        selected = [c for c in CASES if c.suite == "smoke"]
    elif suite == "correctness":
        selected = [c for c in CASES if c.suite == "correctness"]
    elif suite == "full":
        selected = list(CASES)
    else:
        raise ValueError(f"unknown suite {suite!r}")
    if case_filter:
        selected = [c for c in selected if c.case_id == case_filter]
        if not selected:
            raise ValueError(f"case_id {case_filter!r} not found in suite {suite!r}")
    return selected


def run_single_case(
    case: VarfCase,
    *,
    profile: str,
    seed: int,
    out_dir: pathlib.Path,
    timeout_secs: int,
    git_commit: str,
    git_dirty: bool,
    source_tree_sha256: str,
    tool_versions: dict[str, str],
    fixture_sha256: str,
    dry_run: bool = False,
    command_override: list[str] | None = None,
) -> dict[str, Any]:
    cmd = command_override if command_override is not None else case.command
    started_utc = dt.datetime.now(dt.timezone.utc).isoformat()
    artifacts_dir = out_dir / "artifacts"
    artifacts_dir.mkdir(parents=True, exist_ok=True)
    log_path = artifacts_dir / f"{case.case_id}.log"

    if dry_run:
        log_path.write_text(f"[DRY_RUN] command={' '.join(cmd)}\n", encoding="utf-8")
        return {
            "schema_version": SCHEMA_VERSION,
            "requirements": case.requirements,
            "test_id": case.test_id,
            "case_id": case.case_id,
            "git_commit": git_commit,
            "git_dirty": git_dirty,
            "source_tree_sha256": source_tree_sha256,
            "tool_versions": tool_versions,
            "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
            "hardware": {"cpu_count": os.cpu_count() or 1},
            "profile": profile,
            "feature_flags": "default",
            "seed": seed,
            "fixture_sha256": fixture_sha256,
            "command": " ".join(cmd),
            "started_utc": started_utc,
            "duration_ms": 0,
            "exit_code": 0,
            "expected": case.expected,
            "actual": "dry-run only (not executed)",
            "status": "NOT_RUN",
            "metrics": {},
            "artifact_paths": [{"path": str(log_path.relative_to(out_dir)), "sha256": sha256_file(log_path)}],
            "limitations": ["dry-run mode"],
            "reviewer_identity": "VARF",
            "reviewer_status": "PENDING",
            "mandatory": case.mandatory,
        }

    t0 = time.monotonic()
    exit_code: int
    status: str
    actual: str
    with tempfile.TemporaryDirectory(prefix=f"varf_{case.case_id}_") as case_tmp:
        env = os.environ.copy()
        env["CARGO_INCREMENTAL"] = "0"
        env["VARF_SEED"] = str(seed)
        env["VARF_PROFILE"] = profile
        env["VARF_CASE_TMPDIR"] = case_tmp
        env["TMPDIR"] = case_tmp

        def _apply_limits() -> None:
            if os.name == "posix":
                try:
                    os.setsid()
                except Exception:
                    pass
            if resource is not None:
                try:
                    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
                except Exception:
                    pass
                try:
                    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
                    cap = min(hard, max(soft, 4096)) if hard != resource.RLIM_INFINITY else 4096
                    resource.setrlimit(resource.RLIMIT_NOFILE, (cap, hard))
                except Exception:
                    pass

        proc = subprocess.Popen(
            cmd,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            preexec_fn=_apply_limits if os.name == "posix" else None,
            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0,
        )
        try:
            stdout_txt, stderr_txt = proc.communicate(timeout=timeout_secs)
            exit_code = proc.returncode
            combined = (
                f"[VARF] case={case.case_id} exit_code={exit_code}\n"
                + stdout_txt
                + ("\n--- STDERR ---\n" + stderr_txt if stderr_txt else "")
            )
            log_path.write_text(combined, encoding="utf-8")
            if exit_code == 0:
                status = "PASS"
                actual = f"command exited 0 ({len(combined.splitlines())} output lines)"
            else:
                status = "FAIL"
                actual = f"command exited {exit_code}"
        except subprocess.TimeoutExpired:
            if os.name == "posix":
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except Exception:
                    proc.kill()
            else:
                proc.kill()
            stdout_txt, stderr_txt = proc.communicate()
            exit_code = -1
            status = "FAIL"
            actual = f"timed out after {timeout_secs}s (process tree terminated)"
            log_path.write_text(
                f"[TIMEOUT {timeout_secs}s]\n{stdout_txt or ''}\n{stderr_txt or ''}\n",
                encoding="utf-8",
            )

    duration_ms = int((time.monotonic() - t0) * 1000)
    return {
        "schema_version": SCHEMA_VERSION,
        "requirements": case.requirements,
        "test_id": case.test_id,
        "case_id": case.case_id,
        "resource_isolation": {
            "platform": platform.system(),
            "rlimit_core_zero": os.name == "posix" and resource is not None,
            "rlimit_nofile_bounded": os.name == "posix" and resource is not None,
            "process_group_kill_on_timeout": True,
            "limitations": "POSIX rlimits do not provide cgroup CPU/memory/disk isolation on macOS or standard runners",
        },
        "git_commit": git_commit,
        "git_dirty": git_dirty,
        "source_tree_sha256": source_tree_sha256,
        "tool_versions": tool_versions,
        "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "hardware": {"cpu_count": os.cpu_count() or 1},
        "profile": profile,
        "feature_flags": "default",
        "seed": seed,
        "fixture_sha256": fixture_sha256,
        "command": " ".join(cmd),
        "started_utc": started_utc,
        "duration_ms": duration_ms,
        "exit_code": exit_code,
        "expected": case.expected,
        "actual": actual,
        "status": status,
        "metrics": {"duration_ms": duration_ms},
        "artifact_paths": [{"path": str(log_path.relative_to(out_dir)), "sha256": sha256_file(log_path)}],
        "limitations": ["local macOS host only"] if platform.system() == "Darwin" else [],
        "reviewer_identity": "VARF",
        "reviewer_status": "AUTO_RECORDED",
        "mandatory": case.mandatory,
    }


def write_manifest(
    out_dir: pathlib.Path,
    suite: str,
    profile: str,
    seed: int,
    records: list[dict[str, Any]],
    *,
    source_tree_sha256: str = "",
    build_artifact_hashes: dict[str, str] | None = None,
) -> pathlib.Path:
    manifest = {
        "schema_version": SCHEMA_VERSION,
        "framework": "VARF",
        "suite": suite,
        "profile": profile,
        "seed": seed,
        "source_tree_sha256": source_tree_sha256,
        "build_artifact_hashes": build_artifact_hashes or {},
        "generated_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "summary": {
            "total": len(records),
            "pass": sum(1 for r in records if r["status"] == "PASS"),
            "fail": sum(1 for r in records if r["status"] == "FAIL"),
            "blocked": sum(1 for r in records if r["status"] == "BLOCKED"),
            "not_run": sum(1 for r in records if r["status"] == "NOT_RUN"),
        },
        "records": records,
    }
    path = out_dir / "run_manifest.json"
    path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return path


def verify_manifest_dir(manifest_dir: pathlib.Path, *, expected_commit: str | None = None) -> list[str]:
    manifest_path = manifest_dir / "run_manifest.json"
    if not manifest_path.is_file():
        return [f"missing run_manifest.json in {manifest_dir}"]
    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"invalid JSON in {manifest_path}: {exc}"]

    if data.get("schema_version") != SCHEMA_VERSION:
        return [f"unsupported schema_version: {data.get('schema_version')!r}"]
    records = data.get("records")
    if not isinstance(records, list) or not records:
        return ["manifest 'records' must be a non-empty list"]

    errors: list[str] = []
    for idx, rec in enumerate(records):
        cid = rec.get("case_id", f"record[{idx}]")
        for field in REQUIRED_RECORD_FIELDS:
            if field not in rec:
                errors.append(f"{cid}: missing required field '{field}'")
        status = rec.get("status")
        if status not in ALLOWED_STATUSES:
            errors.append(f"{cid}: invalid status {status!r}")
        if expected_commit and rec.get("git_commit") != expected_commit:
            errors.append(f"{cid}: stale git_commit {rec.get('git_commit')!r} != {expected_commit!r}")
        if status == "PASS":
            for non_null_field in (
                "git_commit",
                "started_utc",
                "duration_ms",
                "exit_code",
                "actual",
                "fixture_sha256",
                "command",
            ):
                if rec.get(non_null_field) is None or rec.get(non_null_field) == "":
                    errors.append(f"{cid}: PASS record has null/empty '{non_null_field}'")
            if rec.get("exit_code") != 0:
                errors.append(f"{cid}: PASS record has nonzero exit_code {rec.get('exit_code')!r}")
        if rec.get("mandatory", True) and status != "PASS":
            errors.append(f"{cid}: mandatory case status is {status!r} (must be PASS)")

        arts = rec.get("artifact_paths", [])
        if not isinstance(arts, list) or not arts:
            errors.append(f"{cid}: missing artifact_paths")
            continue
        for art in arts:
            rel = art.get("path")
            digest = art.get("sha256")
            if not rel or not digest:
                errors.append(f"{cid}: malformed artifact entry {art!r}")
                continue
            art_path = manifest_dir / rel
            if not art_path.is_file():
                errors.append(f"{cid}: missing artifact file {art_path}")
            elif art_path.stat().st_size == 0:
                errors.append(f"{cid}: empty artifact file {art_path}")
            elif sha256_file(art_path) != digest:
                errors.append(f"{cid}: SHA-256 mismatch for {rel}")
    return errors


def run_self_test() -> int:
    """VF-032: Deliberately failing canaries, timeout, tamper & cleanup verification."""
    git_commit, git_dirty = capture_git_info()
    src_sha = compute_source_tree_sha256()
    tools = capture_tool_versions()
    fix_sha = compute_fixture_digest()

    with tempfile.TemporaryDirectory(prefix="varf_selftest_") as tmp:
        root_tmp = pathlib.Path(tmp)
        canary_case = VarfCase(
            case_id="VARF-CANARY-FAIL",
            test_id="VF-032",
            suite="smoke",
            requirements=["T01", "VF-032"],
            command=[sys.executable, "-c", "import sys; print('canary fail'); sys.exit(2)"],
            expected="Must report FAIL on nonzero exit",
        )
        rec_fail = run_single_case(
            canary_case,
            profile="disk",
            seed=42,
            out_dir=root_tmp / "fail_run",
            timeout_secs=10,
            git_commit=git_commit,
            git_dirty=git_dirty,
            source_tree_sha256=src_sha,
            tool_versions=tools,
            fixture_sha256=fix_sha,
        )
        assert rec_fail["status"] == "FAIL", f"expected FAIL, got {rec_fail}"

        timeout_case = VarfCase(
            case_id="VARF-CANARY-TIMEOUT",
            test_id="VF-032",
            suite="smoke",
            requirements=["T01", "VF-032"],
            command=[sys.executable, "-c", "import time; time.sleep(5)"],
            expected="Must report FAIL on timeout",
        )
        rec_to = run_single_case(
            timeout_case,
            profile="disk",
            seed=42,
            out_dir=root_tmp / "timeout_run",
            timeout_secs=1,
            git_commit=git_commit,
            git_dirty=git_dirty,
            source_tree_sha256=src_sha,
            tool_versions=tools,
            fixture_sha256=fix_sha,
        )
        assert rec_to["status"] == "FAIL" and "timed out" in rec_to["actual"], rec_to

        # Verify VF-030 rejects tampered SHA-256 and missing artifact
        tamper_dir = root_tmp / "tamper_run"
        ok_case = VarfCase(
            case_id="VARF-CANARY-OK",
            test_id="VF-032",
            suite="smoke",
            requirements=["T01"],
            command=[sys.executable, "-c", "print('ok')"],
            expected="exit 0",
        )
        rec_ok = run_single_case(
            ok_case,
            profile="memory",
            seed=42,
            out_dir=tamper_dir,
            timeout_secs=10,
            git_commit=git_commit,
            git_dirty=git_dirty,
            source_tree_sha256=src_sha,
            tool_versions=tools,
            fixture_sha256=fix_sha,
        )
        write_manifest(tamper_dir, "smoke", "memory", 42, [rec_ok], source_tree_sha256=src_sha)
        assert not verify_manifest_dir(tamper_dir, expected_commit=git_commit)
        art_file = tamper_dir / rec_ok["artifact_paths"][0]["path"]
        art_file.write_text("tampered\n", encoding="utf-8")
        errs = verify_manifest_dir(tamper_dir, expected_commit=git_commit)
        assert any("SHA-256 mismatch" in e for e in errs), errs
        art_file.unlink()
        errs_missing = verify_manifest_dir(tamper_dir, expected_commit=git_commit)
        assert any("missing artifact file" in e for e in errs_missing), errs_missing

        # Verify OD-80 pipeline failure propagation (bash -o pipefail)
        if os.name != "nt":
            pipe_case = VarfCase(
                case_id="VARF-CANARY-PIPEFAIL",
                test_id="VF-032",
                suite="smoke",
                requirements=["OD-80"],
                command=["bash", "-o", "pipefail", "-c", "exit 9 | cat"],
                expected="Must report FAIL with exit code 9",
            )
            rec_pipe = run_single_case(
                pipe_case,
                profile="memory",
                seed=42,
                out_dir=root_tmp / "pipe_run",
                timeout_secs=10,
                git_commit=git_commit,
                git_dirty=git_dirty,
                source_tree_sha256=src_sha,
                tool_versions=tools,
                fixture_sha256=fix_sha,
            )
            assert rec_pipe["status"] == "FAIL" and rec_pipe["exit_code"] == 9, rec_pipe

        # Verify OD-80 empty artifact rejection
        empty_dir = root_tmp / "empty_run"
        rec_empty = run_single_case(
            ok_case,
            profile="memory",
            seed=42,
            out_dir=empty_dir,
            timeout_secs=10,
            git_commit=git_commit,
            git_dirty=git_dirty,
            source_tree_sha256=src_sha,
            tool_versions=tools,
            fixture_sha256=fix_sha,
        )
        empty_art = empty_dir / rec_empty["artifact_paths"][0]["path"]
        empty_art.write_text("", encoding="utf-8")
        rec_empty["artifact_paths"][0]["sha256"] = sha256_bytes(b"")
        write_manifest(empty_dir, "smoke", "memory", 42, [rec_empty], source_tree_sha256=src_sha)
        errs_empty = verify_manifest_dir(empty_dir, expected_commit=git_commit)
        assert any("empty artifact file" in e for e in errs_empty), errs_empty

        # Verify OD-80 skipped mandatory test rejection
        skip_dir = root_tmp / "skip_run"
        rec_skip = dict(rec_ok)
        rec_skip["status"] = "NOT_RUN"
        (skip_dir / "artifacts").mkdir(parents=True, exist_ok=True)
        (skip_dir / rec_skip["artifact_paths"][0]["path"]).write_text("skipped\n", encoding="utf-8")
        rec_skip["artifact_paths"][0]["sha256"] = sha256_bytes(b"skipped\n")
        write_manifest(skip_dir, "smoke", "memory", 42, [rec_skip], source_tree_sha256=src_sha)
        errs_skip = verify_manifest_dir(skip_dir, expected_commit=git_commit)
        assert any("mandatory case status" in e for e in errs_skip), errs_skip

        # Verify OD-80 qualification workflow YAML integrity (shell: bash + no continue-on-error: true)
        wf_dir = ROOT / ".github" / "workflows"
        for wf_path in sorted(wf_dir.glob("qualify-*.yml")):
            wf_txt = wf_path.read_text(encoding="utf-8")
            assert "shell: bash" in wf_txt, f"{wf_path.name} missing defaults.run.shell: bash"
            assert "continue-on-error: true" not in wf_txt, f"{wf_path.name} has continue-on-error: true"

    print("VARF self-test (VF-030 & VF-032 canaries): PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="VARF Automated Validation & Reliability Framework (T01)")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("list", help="List registered VARF cases")
    sub.add_parser("self-test", help="Run VF-030 & VF-032 harness self-validation canaries")

    p_run = sub.add_parser("run", help="Execute a VARF test suite")
    p_run.add_argument("--suite", required=True, choices=["smoke", "correctness", "full"])
    p_run.add_argument("--profile", required=True, choices=["memory", "disk", "hybrid"])
    p_run.add_argument("--seed", type=int, default=42)
    p_run.add_argument("--out", required=True, type=pathlib.Path)
    p_run.add_argument("--case", default=None)
    p_run.add_argument("--dry-run", action="store_true")
    p_run.add_argument("--timeout-secs", type=int, default=300)
    p_run.add_argument("--target", default=None, help="Optional loopback test endpoint (production targets rejected)")

    p_ver = sub.add_parser("verify-manifest", help="Validate run_manifest.json integrity (VF-030)")
    p_ver.add_argument("dir", type=pathlib.Path)

    args = parser.parse_args()
    if args.cmd == "list":
        for c in CASES:
            print(f"{c.case_id}\t{c.suite}\t{c.test_id}\t{','.join(c.requirements)}")
        return 0

    if args.cmd == "self-test":
        return run_self_test()

    if args.cmd == "verify-manifest":
        commit, _ = capture_git_info()
        errs = verify_manifest_dir(args.dir.resolve(), expected_commit=commit)
        if errs:
            for e in errs:
                print(f"ERROR: {e}", file=sys.stderr)
            return 1
        print(f"Manifest integrity verified: {args.dir}")
        return 0

    if args.cmd == "run":
        try:
            validate_safety_target(args.target)
            out_dir = validate_safe_out_dir(args.out)
        except ValueError as exc:
            print(f"SAFETY REJECTION: {exc}", file=sys.stderr)
            return 2

        if args.profile not in SUPPORTED_PROFILES:
            out_dir.mkdir(parents=True, exist_ok=True)
            print(f"PROFILE UNSUPPORTED IN T01 RUNNER: {args.profile!r} (supported: memory, disk)", file=sys.stderr)
            return 2

        selected = select_cases(args.suite, args.case)
        commit, dirty = capture_git_info()
        src_sha = compute_source_tree_sha256()
        bin_hashes = collect_build_artifact_hashes()
        tools = capture_tool_versions()
        fix_sha = compute_fixture_digest()
        out_dir.mkdir(parents=True, exist_ok=True)

        records = [
            run_single_case(
                c,
                profile=args.profile,
                seed=args.seed,
                out_dir=out_dir,
                timeout_secs=args.timeout_secs,
                git_commit=commit,
                git_dirty=dirty,
                source_tree_sha256=src_sha,
                tool_versions=tools,
                fixture_sha256=fix_sha,
                dry_run=args.dry_run,
            )
            for c in selected
        ]
        manifest_path = write_manifest(
            out_dir,
            args.suite,
            args.profile,
            args.seed,
            records,
            source_tree_sha256=src_sha,
            build_artifact_hashes=bin_hashes,
        )
        print(f"Wrote VARF manifest: {manifest_path}")
        if args.dry_run:
            return 0
        errs = verify_manifest_dir(out_dir, expected_commit=commit)
        if errs:
            for e in errs:
                print(f"GATE ERROR: {e}", file=sys.stderr)
            return 1
        return 0

    return 1


if __name__ == "__main__":
    sys.exit(main())
