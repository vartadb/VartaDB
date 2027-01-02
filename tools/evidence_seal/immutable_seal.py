#!/usr/bin/env python3
"""Reusable 8-step immutable evidence sealing library and CLI (Wave 89 Track E).

Enforces strict ordering so no hashed evidence artifact is ever mutated after
``SHA256SUMS.txt`` is generated:

    1. finish_workload        - Run and complete the workload
    2. graceful_terminate     - Terminate background services/workers and wait for exit
    3. drain_flush_logs       - Drain pipes/buffers and fsync evidence log files
    4. power_restore          - Restore host power settings (optional hook)
    5. finalize_evidence      - Write final metadata/provenance/summary lines
    6. generate_manifest      - Atomically write SHA256SUMS.txt (temp + fsync + os.replace)
    7. write_detached_outputs - Atomically write detached validation_result.json,
                                validation_status.txt, and hash-bound validation_receipt.json
    8. revalidate_readonly    - Independent read-only revalidation of manifest + detached outputs

Zero third-party dependencies. Never modifies frozen candidates or historical archives.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import pathlib
import sys
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

SCHEMA_VERSION = 1
SEAL_MODE = "eight_step_immutable_v1"
VALID_STATUSES = ("PASS", "FAIL", "PARTIAL", "INTERRUPTED")

MANIFEST_FILENAME = "SHA256SUMS.txt"
RESULT_FILENAME = "validation_result.json"
STATUS_FILENAME = "validation_status.txt"
RECEIPT_FILENAME = "validation_receipt.json"

DETACHED_OUTPUT_NAMES = frozenset(
    {
        MANIFEST_FILENAME,
        RESULT_FILENAME,
        STATUS_FILENAME,
        RECEIPT_FILENAME,
    }
)
DEFAULT_EXCLUDED_NAMES = frozenset({"master.key"}) | DETACHED_OUTPUT_NAMES

STEP_ORDER: Tuple[str, ...] = (
    "finish_workload",
    "graceful_terminate",
    "drain_flush_logs",
    "power_restore",
    "finalize_evidence",
    "generate_manifest",
    "write_detached_outputs",
    "revalidate_readonly",
)

_HASH_CHUNK_SIZE = 1024 * 1024


class SealOrderingError(RuntimeError):
    """Raised when sealing steps are invoked out of the mandatory 8-step order."""


class SealVerificationError(RuntimeError):
    """Raised when immutable sealing invariants fail during generation or binding."""


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(_HASH_CHUNK_SIZE)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def _fsync_dir(directory: pathlib.Path) -> None:
    if os.name == "nt":
        return
    flags = os.O_RDONLY
    if hasattr(os, "O_DIRECTORY"):
        flags |= os.O_DIRECTORY
    fd: Optional[int] = None
    try:
        fd = os.open(str(directory), flags)
        os.fsync(fd)
    except OSError:
        # Some filesystems (e.g., certain virtual/overlay mounts) reject dir fsync.
        pass
    finally:
        if fd is not None:
            os.close(fd)


def atomic_write_bytes(path: pathlib.Path, data: bytes) -> str:
    """Write bytes atomically via temp file + fsync + os.replace; returns SHA-256 hex."""
    parent = path.parent
    parent.mkdir(parents=True, exist_ok=True)
    tmp_path = parent / f".{path.name}.tmp.{os.getpid()}"
    try:
        with tmp_path.open("wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_path, path)
        _fsync_dir(parent)
    except BaseException:
        try:
            if tmp_path.exists():
                tmp_path.unlink()
        except OSError:
            pass
        raise
    return sha256_bytes(data)


def atomic_write_text(path: pathlib.Path, text: str) -> str:
    return atomic_write_bytes(path, text.encode("utf-8"))


def normalize_manifest_path(raw: str) -> Optional[str]:
    """Normalize a relative POSIX manifest path, rejecting unsafe or traversal paths."""
    if "\x00" in raw or "\\" in raw:
        return None
    rel = raw.strip()
    if rel.startswith("*"):
        rel = rel[1:]
    if not rel:
        return None
    # Reject leading drive letters such as "C:/foo" or absolute paths.
    if rel.startswith("/"):
        return None
    if len(rel) >= 2 and rel[1] == ":" and rel[0].isalpha():
        return None
    while rel.startswith("./"):
        rel = rel[2:]
    if not rel or rel == ".":
        return None
    raw_parts = rel.split("/")
    if any(part == ".." or part == "" for part in raw_parts):
        return None
    norm = pathlib.PurePosixPath(*raw_parts)
    if norm.is_absolute() or ".." in norm.parts:
        return None
    return norm.as_posix()


def _is_temp_artifact(filename: str) -> bool:
    return ".tmp." in filename


def _is_valid_sha256_hex(digest: str) -> bool:
    return len(digest) == 64 and all(c in "0123456789abcdefABCDEF" for c in digest)


def generate_manifest(
    run_dir: pathlib.Path,
    *,
    excluded_names: Iterable[str] = (),
    excluded_prefixes: Iterable[str] = (),
    max_depth: Optional[int] = None,
    manifest_name: str = MANIFEST_FILENAME,
) -> Dict[str, Any]:
    """Step 6: Atomically generate SHA256SUMS.txt over finalized immutable evidence files."""
    root_dir = run_dir.resolve()
    if not root_dir.is_dir():
        raise FileNotFoundError(f"run directory does not exist: {root_dir}")
    if max_depth is not None and max_depth < 0:
        raise ValueError("max_depth must be >= 0 or None")

    excluded = set(DEFAULT_EXCLUDED_NAMES) | set(excluded_names) | {manifest_name}
    prefixes = tuple(p.lstrip("./") for p in excluded_prefixes if p)

    entries: List[Tuple[str, str]] = []
    for cur_root, dirs, files in os.walk(root_dir, followlinks=False):
        cur_path = pathlib.Path(cur_root)
        rel_dir = cur_path.relative_to(root_dir)
        depth = 0 if str(rel_dir) == "." else len(rel_dir.parts)
        dirs.sort()
        if max_depth is not None and depth >= max_depth:
            dirs[:] = []
        for fname in sorted(files):
            if fname in excluded or _is_temp_artifact(fname):
                continue
            fp = cur_path / fname
            if fp.is_symlink() or not fp.is_file():
                continue
            rel = fp.relative_to(root_dir).as_posix()
            if prefixes and any(rel.startswith(pfx) for pfx in prefixes):
                continue
            digest = sha256_file(fp)
            entries.append((f"./{rel}", digest))

    entries.sort(key=lambda item: item[0])
    content = "".join(f"{digest}  {rel}\n" for rel, digest in entries)
    manifest_path = root_dir / manifest_name
    manifest_sha = atomic_write_text(manifest_path, content)
    return {
        "manifest_path": str(manifest_path),
        "manifest_sha256": manifest_sha,
        "entry_count": len(entries),
        "entries": {rel[2:]: digest for rel, digest in entries},
    }


def verify_manifest(
    run_dir: pathlib.Path,
    *,
    manifest_name: str = MANIFEST_FILENAME,
    required_files: Sequence[str] = (),
    excluded_names: Iterable[str] = (),
    excluded_prefixes: Iterable[str] = (),
) -> Dict[str, Any]:
    """Read-only verification of SHA256SUMS.txt integrity and safety invariants."""
    root_dir = run_dir.resolve()
    manifest_path = root_dir / manifest_name
    reasons: List[str] = []
    entry_map: Dict[str, str] = {}
    manifest_sha: Optional[str] = None
    checked_count = 0

    excluded = set(excluded_names) | {"master.key"}
    detached = set(DETACHED_OUTPUT_NAMES) | {manifest_name}
    prefixes = tuple(p.lstrip("./") for p in excluded_prefixes if p)

    if not root_dir.is_dir():
        return {
            "ok": False,
            "status": "FAIL",
            "manifest_sha256": None,
            "checked_count": 0,
            "reasons": [f"FAIL:missing run directory: {run_dir}"],
            "entry_map": {},
        }

    if not manifest_path.exists() or manifest_path.is_symlink() or not manifest_path.is_file():
        return {
            "ok": False,
            "status": "FAIL",
            "manifest_sha256": None,
            "checked_count": 0,
            "reasons": [f"FAIL:missing {manifest_name}"],
            "entry_map": {},
        }

    raw_bytes = manifest_path.read_bytes()
    manifest_sha = sha256_bytes(raw_bytes)
    text = raw_bytes.decode("utf-8", errors="replace")

    for lineno, line in enumerate(text.splitlines(), start=1):
        if not line.strip():
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            reasons.append(f"FAIL:malformed {manifest_name} line {lineno}")
            continue
        exp_digest, raw_rel = parts
        if not _is_valid_sha256_hex(exp_digest):
            reasons.append(f"FAIL:invalid checksum digest in {manifest_name} line {lineno}")
            continue
        rel = normalize_manifest_path(raw_rel)
        if rel is None:
            reasons.append(f"FAIL:unsafe path in {manifest_name} line {lineno}: {raw_rel!r}")
            continue
        if rel in entry_map:
            reasons.append(f"FAIL:duplicate manifest entry in {manifest_name}: {rel}")
            continue
        norm_name = pathlib.PurePosixPath(rel).name
        if norm_name in detached:
            reasons.append(f"FAIL:detached output must not appear in {manifest_name}: {rel}")
            continue
        entry_map[rel] = exp_digest.lower()
        if norm_name in excluded:
            continue
        if prefixes and any(rel.startswith(pfx) for pfx in prefixes):
            continue

        candidate = root_dir / rel
        if candidate.is_symlink():
            reasons.append(f"FAIL:symlink entry rejected in {manifest_name}: {rel}")
            continue
        resolved = candidate.resolve()
        try:
            resolved.relative_to(root_dir)
        except ValueError:
            reasons.append(f"FAIL:checksum path escapes run directory: {rel}")
            continue
        if not resolved.exists() or not resolved.is_file():
            reasons.append(f"FAIL:missing file referenced by {manifest_name}: {rel}")
            continue
        actual_digest = sha256_file(resolved)
        checked_count += 1
        if actual_digest != exp_digest.lower():
            reasons.append(
                f"FAIL:checksum mismatch: {rel} (expected={exp_digest.lower()}, actual={actual_digest})"
            )

    for req in required_files:
        norm_req = normalize_manifest_path(req)
        if norm_req is None:
            reasons.append(f"FAIL:invalid required file path: {req!r}")
            continue
        if norm_req not in entry_map:
            reasons.append(f"FAIL:manifest missing mandatory file: {norm_req}")

    ok = len(reasons) == 0
    return {
        "ok": ok,
        "status": "PASS" if ok else "FAIL",
        "manifest_sha256": manifest_sha,
        "checked_count": checked_count,
        "reasons": reasons,
        "entry_map": entry_map,
    }


def write_detached_outputs(
    run_dir: pathlib.Path,
    *,
    run_id: str,
    status: str,
    reasons: Sequence[str] = (),
    validator_sha256: Optional[str] = None,
    metadata: Optional[Dict[str, Any]] = None,
    manifest_name: str = MANIFEST_FILENAME,
    step_trace: Optional[Sequence[Dict[str, Any]]] = None,
    primary_provenance_file: Optional[str] = None,
    result_name: str = RESULT_FILENAME,
    status_name: str = STATUS_FILENAME,
    receipt_name: str = RECEIPT_FILENAME,
) -> Dict[str, Any]:
    """Step 7: Atomically write detached validation result, status, and hash-bound receipt.

    Never modifies ``SHA256SUMS.txt`` or any file covered by it.
    """
    root_dir = run_dir.resolve()
    if status not in VALID_STATUSES:
        raise ValueError(f"invalid status {status!r}; expected one of {VALID_STATUSES}")
    manifest_path = root_dir / manifest_name
    if not manifest_path.is_file():
        raise SealVerificationError(f"cannot write detached outputs before {manifest_name} exists")

    sums_sha_before = sha256_file(manifest_path)

    prov_name: Optional[str] = None
    prov_sha: Optional[str] = None
    if primary_provenance_file is not None:
        norm_prov = normalize_manifest_path(primary_provenance_file)
        if norm_prov is None:
            raise ValueError(f"unsafe primary_provenance_file: {primary_provenance_file!r}")
        prov_path = root_dir / norm_prov
        if prov_path.is_file() and not prov_path.is_symlink():
            prov_name = norm_prov
            prov_sha = sha256_file(prov_path)
    else:
        for candidate_name in ("provenance.txt", "PROVENANCE.txt"):
            cand = root_dir / candidate_name
            if cand.is_file() and not cand.is_symlink():
                prov_name = candidate_name
                prov_sha = sha256_file(cand)
                break

    result_payload: Dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "seal_mode": SEAL_MODE,
        "run_id": run_id,
        "status": status,
        "reasons": list(reasons),
    }
    if metadata:
        result_payload["metadata"] = dict(metadata)

    res_sha = atomic_write_text(root_dir / result_name, json.dumps(result_payload, indent=2) + "\n")
    status_sha = atomic_write_text(root_dir / status_name, f"{status}\n")

    receipt_payload: Dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "seal_mode": SEAL_MODE,
        "run_id": run_id,
        "status": status,
        "validated_at": _utc_now(),
        "validator_sha256": validator_sha256,
        "sha256sums_sha256": sums_sha_before,
        "validation_result_sha256": res_sha,
        "validation_status_sha256": status_sha,
    }
    if prov_sha is not None and prov_name is not None:
        receipt_payload["provenance_file"] = prov_name
        receipt_payload["provenance_sha256"] = prov_sha
    if step_trace is not None:
        receipt_payload["step_trace"] = list(step_trace)

    receipt_sha = atomic_write_text(root_dir / receipt_name, json.dumps(receipt_payload, indent=2) + "\n")

    sums_sha_after = sha256_file(manifest_path)
    if sums_sha_after != sums_sha_before:
        raise SealVerificationError(f"{manifest_name} mutated while writing detached outputs")

    return {
        "result_path": str(root_dir / result_name),
        "status_path": str(root_dir / status_name),
        "receipt_path": str(root_dir / receipt_name),
        "sha256sums_sha256": sums_sha_before,
        "validation_result_sha256": res_sha,
        "validation_status_sha256": status_sha,
        "validation_receipt_sha256": receipt_sha,
        "provenance_sha256": prov_sha,
        "receipt": receipt_payload,
    }


def _validate_step_trace(step_trace: Any) -> List[str]:
    issues: List[str] = []
    if not isinstance(step_trace, list) or not step_trace:
        return ["FAIL:receipt step_trace must be a non-empty list"]
    observed: List[str] = []
    for idx, entry in enumerate(step_trace, start=1):
        if not isinstance(entry, dict) or not isinstance(entry.get("step"), str):
            issues.append(f"FAIL:receipt step_trace entry {idx} is malformed")
            return issues
        observed.append(entry["step"])
    expected_prefix = list(STEP_ORDER[: len(observed)])
    if observed != expected_prefix:
        issues.append(
            f"FAIL:receipt step_trace out of order: observed={observed}, expected_prefix={expected_prefix}"
        )
    return issues


def revalidate_readonly(
    run_dir: pathlib.Path,
    *,
    expected_run_id: Optional[str] = None,
    required_files: Sequence[str] = (),
    excluded_names: Iterable[str] = (),
    excluded_prefixes: Iterable[str] = (),
    require_receipt: bool = True,
    manifest_name: str = MANIFEST_FILENAME,
    result_name: str = RESULT_FILENAME,
    status_name: str = STATUS_FILENAME,
    receipt_name: str = RECEIPT_FILENAME,
    primary_provenance_file: Optional[str] = None,
) -> Dict[str, Any]:
    """Step 8: Independent strictly read-only revalidation of sealed run evidence."""
    root_dir = run_dir.resolve()
    manifest_res = verify_manifest(
        root_dir,
        manifest_name=manifest_name,
        required_files=required_files,
        excluded_names=excluded_names,
        excluded_prefixes=excluded_prefixes,
    )
    reasons: List[str] = list(manifest_res["reasons"])
    sums_sha: Optional[str] = manifest_res["manifest_sha256"]
    entry_map: Dict[str, str] = manifest_res["entry_map"]
    recorded_status: Optional[str] = None
    receipt_verified = False

    val_res_p = root_dir / result_name
    val_res_obj: Optional[Dict[str, Any]] = None
    val_res_sha: Optional[str] = None
    if val_res_p.exists():
        if val_res_p.is_symlink() or not val_res_p.is_file():
            reasons.append(f"FAIL:{result_name} must be a regular file")
        else:
            vr_bytes = val_res_p.read_bytes()
            val_res_sha = sha256_bytes(vr_bytes)
            try:
                parsed = json.loads(vr_bytes.decode("utf-8"))
                if (
                    not isinstance(parsed, dict)
                    or parsed.get("status") not in VALID_STATUSES
                    or not isinstance(parsed.get("reasons"), list)
                ):
                    raise ValueError(f"unexpected {result_name} schema")
                val_res_obj = parsed
                recorded_status = parsed["status"]
                if expected_run_id is not None and parsed.get("run_id") != expected_run_id:
                    reasons.append(f"FAIL:{result_name} run_id mismatch")
                if parsed["status"] != "PASS":
                    reasons.append(f"FAIL:recorded {result_name} status={parsed['status']}")
            except Exception as exc:
                reasons.append(f"FAIL:corrupt {result_name}: {exc}")
    elif require_receipt:
        reasons.append(f"FAIL:missing {result_name}")

    val_status_p = root_dir / status_name
    val_status_txt: Optional[str] = None
    val_status_sha: Optional[str] = None
    if val_status_p.exists():
        if val_status_p.is_symlink() or not val_status_p.is_file():
            reasons.append(f"FAIL:{status_name} must be a regular file")
        else:
            vs_bytes = val_status_p.read_bytes()
            val_status_sha = sha256_bytes(vs_bytes)
            val_status_txt = vs_bytes.decode("utf-8", errors="replace").strip()
            if val_status_txt not in VALID_STATUSES:
                reasons.append(f"FAIL:invalid {status_name} value={val_status_txt!r}")
            else:
                if recorded_status is None:
                    recorded_status = val_status_txt
                if val_res_obj is not None and val_res_obj["status"] != val_status_txt:
                    reasons.append(
                        f"FAIL:{status_name} ({val_status_txt}) disagrees with "
                        f"{result_name} ({val_res_obj['status']})"
                    )
                if val_res_obj is None and val_status_txt != "PASS":
                    reasons.append(f"FAIL:recorded {status_name} status={val_status_txt}")
    elif require_receipt:
        reasons.append(f"FAIL:missing {status_name}")

    receipt_p = root_dir / receipt_name
    if receipt_p.exists():
        if receipt_p.is_symlink() or not receipt_p.is_file():
            reasons.append(f"FAIL:{receipt_name} must be a regular file")
        else:
            rec_before = len(reasons)
            try:
                receipt = json.loads(receipt_p.read_text(encoding="utf-8"))
                if not isinstance(receipt, dict):
                    raise ValueError("receipt must be a JSON object")
            except Exception as exc:
                reasons.append(f"FAIL:corrupt {receipt_name}: {exc}")
            else:
                rec_status = receipt.get("status")
                if rec_status not in VALID_STATUSES:
                    reasons.append(f"FAIL:invalid {receipt_name} status={rec_status!r}")
                else:
                    if recorded_status is None:
                        recorded_status = rec_status
                    if val_status_txt is not None and rec_status != val_status_txt:
                        reasons.append(
                            f"FAIL:{receipt_name} status ({rec_status}) disagrees with "
                            f"{status_name} ({val_status_txt})"
                        )
                    if val_res_obj is not None and rec_status != val_res_obj["status"]:
                        reasons.append(
                            f"FAIL:{receipt_name} status ({rec_status}) disagrees with "
                            f"{result_name} ({val_res_obj['status']})"
                        )
                if expected_run_id is not None and receipt.get("run_id") != expected_run_id:
                    reasons.append(f"FAIL:{receipt_name} run_id mismatch")
                if (
                    val_res_obj is not None
                    and isinstance(val_res_obj.get("run_id"), str)
                    and receipt.get("run_id") != val_res_obj["run_id"]
                ):
                    reasons.append(f"FAIL:{receipt_name} run_id disagrees with {result_name}")
                if not isinstance(receipt.get("sha256sums_sha256"), str):
                    reasons.append(f"FAIL:{receipt_name} missing sha256sums_sha256")
                elif sums_sha is not None and receipt["sha256sums_sha256"] != sums_sha:
                    reasons.append(f"FAIL:{receipt_name} sha256sums_sha256 mismatch")
                if not isinstance(receipt.get("validation_result_sha256"), str):
                    reasons.append(f"FAIL:{receipt_name} missing validation_result_sha256")
                elif val_res_sha is not None and receipt["validation_result_sha256"] != val_res_sha:
                    reasons.append(f"FAIL:{receipt_name} validation_result_sha256 mismatch")
                if not isinstance(receipt.get("validation_status_sha256"), str):
                    reasons.append(f"FAIL:{receipt_name} missing validation_status_sha256")
                elif val_status_sha is not None and receipt["validation_status_sha256"] != val_status_sha:
                    reasons.append(f"FAIL:{receipt_name} validation_status_sha256 mismatch")
                if "provenance_sha256" in receipt:
                    prov_key = primary_provenance_file or receipt.get("provenance_file")
                    if not isinstance(prov_key, str):
                        reasons.append(f"FAIL:{receipt_name} missing provenance_file for provenance_sha256")
                    else:
                        norm_prov = normalize_manifest_path(prov_key)
                        if norm_prov is None:
                            reasons.append(f"FAIL:{receipt_name} unsafe provenance_file: {prov_key!r}")
                        else:
                            prov_p = root_dir / norm_prov
                            if not prov_p.is_file() or prov_p.is_symlink():
                                reasons.append(f"FAIL:{receipt_name} missing provenance file: {norm_prov}")
                            else:
                                actual_prov = sha256_file(prov_p)
                                if receipt["provenance_sha256"] != actual_prov:
                                    reasons.append(f"FAIL:{receipt_name} provenance_sha256 mismatch")
                                if norm_prov in entry_map and entry_map[norm_prov] != actual_prov:
                                    reasons.append(
                                        f"FAIL:provenance file {norm_prov} disagrees with {manifest_name}"
                                    )
                if "step_trace" in receipt:
                    reasons.extend(_validate_step_trace(receipt["step_trace"]))
                receipt_verified = len(reasons) == rec_before
    elif require_receipt:
        reasons.append(f"FAIL:missing {receipt_name}")

    if reasons:
        # Preserve INTERRUPTED / PARTIAL when explicitly recorded and manifest itself is intact,
        # otherwise fail closed with FAIL.
        if manifest_res["ok"] and recorded_status in ("INTERRUPTED", "PARTIAL") and all(
            f"status={recorded_status}" in r for r in reasons
        ):
            final_status = recorded_status
        else:
            final_status = "FAIL"
    else:
        final_status = "PASS"

    return {
        "schema_version": SCHEMA_VERSION,
        "seal_mode": SEAL_MODE,
        "status": final_status,
        "reasons": reasons,
        "sha256sums_sha256": sums_sha,
        "checked_count": manifest_res["checked_count"],
        "receipt_verified": receipt_verified,
    }


def _record_step(
    trace: List[Dict[str, Any]],
    expected_step: str,
    fn: Optional[Callable[[], Any]],
) -> Tuple[Any, Optional[BaseException]]:
    idx = len(trace)
    if idx >= len(STEP_ORDER) or STEP_ORDER[idx] != expected_step:
        raise SealOrderingError(
            f"expected step {STEP_ORDER[idx] if idx < len(STEP_ORDER) else '<done>'}, got {expected_step}"
        )
    started = _utc_now()
    if fn is None:
        trace.append(
            {
                "index": idx + 1,
                "step": expected_step,
                "status": "SKIPPED",
                "started_at": started,
                "finished_at": _utc_now(),
            }
        )
        return None, None
    try:
        result = fn()
    except BaseException as exc:
        trace.append(
            {
                "index": idx + 1,
                "step": expected_step,
                "status": "ERROR",
                "error": f"{type(exc).__name__}: {exc}",
                "started_at": started,
                "finished_at": _utc_now(),
            }
        )
        return None, exc
    trace.append(
        {
            "index": idx + 1,
            "step": expected_step,
            "status": "OK",
            "started_at": started,
            "finished_at": _utc_now(),
        }
    )
    return result, None


def execute_eight_step_seal(
    run_dir: pathlib.Path,
    *,
    run_id: str,
    finish_workload: Callable[[], None],
    graceful_terminate: Callable[[], None],
    drain_flush_logs: Callable[[], None],
    power_restore: Optional[Callable[[], None]] = None,
    finalize_evidence: Callable[[str, List[str]], None],
    required_files: Sequence[str] = (),
    excluded_names: Iterable[str] = (),
    excluded_prefixes: Iterable[str] = (),
    max_depth: Optional[int] = None,
    validator_sha256: Optional[str] = None,
    primary_provenance_file: Optional[str] = None,
    metadata: Optional[Dict[str, Any]] = None,
    extra_validate: Optional[Callable[[pathlib.Path], Sequence[str]]] = None,
) -> Dict[str, Any]:
    """Execute the full 8-step immutable evidence seal pipeline.

    Always fails closed on partial/interrupted runs: cleanup hooks (steps 2-4)
    still execute, step 5 finalizes whatever evidence exists with the failure
    status, step 6 atomically seals ``SHA256SUMS.txt``, step 7 emits detached
    outputs reflecting the failure/interruption, and step 8 runs independent
    read-only revalidation.
    """
    root_dir = run_dir.resolve()
    root_dir.mkdir(parents=True, exist_ok=True)
    trace: List[Dict[str, Any]] = []
    reasons: List[str] = []
    status = "PASS"

    # Step 1: Finish workload
    _, err = _record_step(trace, "finish_workload", finish_workload)
    if err is not None:
        if isinstance(err, (KeyboardInterrupt, SystemExit)):
            status = "INTERRUPTED"
            reasons.append(f"INTERRUPTED:finish_workload aborted ({type(err).__name__}: {err})")
        else:
            status = "FAIL"
            reasons.append(f"FAIL:finish_workload failed ({type(err).__name__}: {err})")

    # Step 2: Graceful terminate (always runs so background writers stop before sealing)
    _, err = _record_step(trace, "graceful_terminate", graceful_terminate)
    if err is not None:
        if status == "PASS":
            status = "FAIL"
        reasons.append(f"FAIL:graceful_terminate failed ({type(err).__name__}: {err})")

    # Step 3: Drain & flush logs (always runs so all buffered output hits disk before sealing)
    _, err = _record_step(trace, "drain_flush_logs", drain_flush_logs)
    if err is not None:
        if status == "PASS":
            status = "FAIL"
        reasons.append(f"FAIL:drain_flush_logs failed ({type(err).__name__}: {err})")

    # Step 4: Power restore (optional hook; runs BEFORE finalize/seal)
    _, err = _record_step(trace, "power_restore", power_restore)
    if err is not None:
        if status == "PASS":
            status = "FAIL"
        reasons.append(f"FAIL:power_restore failed ({type(err).__name__}: {err})")

    # Step 5: Finalize all evidence files (last allowed mutation of hashed files!)
    def _finalize() -> None:
        finalize_evidence(status, list(reasons))

    _, err = _record_step(trace, "finalize_evidence", _finalize)
    if err is not None:
        if status == "PASS":
            status = "FAIL"
        reasons.append(f"FAIL:finalize_evidence failed ({type(err).__name__}: {err})")

    if extra_validate is not None and status == "PASS":
        try:
            extra_issues = list(extra_validate(root_dir))
        except BaseException as exc:
            extra_issues = [f"FAIL:extra_validate failed ({type(exc).__name__}: {exc})"]
        if extra_issues:
            status = "FAIL"
            reasons.extend(extra_issues)

    # Step 6: Atomic SHA256SUMS.txt generation (immutable seal boundary)
    manifest_info, err = _record_step(
        trace,
        "generate_manifest",
        lambda: generate_manifest(
            root_dir,
            excluded_names=excluded_names,
            excluded_prefixes=excluded_prefixes,
            max_depth=max_depth,
        ),
    )
    if err is not None or manifest_info is None:
        raise SealVerificationError(f"Step 6 generate_manifest failed: {err}")

    pre_detached_snapshot = dict(manifest_info["entries"])
    manifest_sha_after_step6 = manifest_info["manifest_sha256"]

    # Step 7: Detached validation outputs + hash-bound receipt
    detached_trace = trace + [
        {
            "index": 7,
            "step": "write_detached_outputs",
            "status": "OK",
            "started_at": _utc_now(),
            "finished_at": _utc_now(),
        }
    ]
    detached_info, err = _record_step(
        trace,
        "write_detached_outputs",
        lambda: write_detached_outputs(
            root_dir,
            run_id=run_id,
            status=status,
            reasons=reasons,
            validator_sha256=validator_sha256,
            metadata=metadata,
            step_trace=detached_trace,
            primary_provenance_file=primary_provenance_file,
        ),
    )
    if err is not None or detached_info is None:
        raise SealVerificationError(f"Step 7 write_detached_outputs failed: {err}")

    # Step 8: Independent read-only revalidation
    reval_info, err = _record_step(
        trace,
        "revalidate_readonly",
        lambda: revalidate_readonly(
            root_dir,
            expected_run_id=run_id,
            required_files=required_files,
            excluded_names=excluded_names,
            excluded_prefixes=excluded_prefixes,
            require_receipt=True,
            primary_provenance_file=primary_provenance_file,
        ),
    )
    if err is not None or reval_info is None:
        raise SealVerificationError(f"Step 8 revalidate_readonly failed: {err}")

    # Post-condition: ensure no hashed file or SHA256SUMS.txt changed during Steps 7-8.
    if reval_info["sha256sums_sha256"] != manifest_sha_after_step6:
        raise SealVerificationError("SHA256SUMS.txt mutated after Step 6")
    for rel, exp_hash in pre_detached_snapshot.items():
        fp = root_dir / rel
        if not fp.is_file() or sha256_file(fp) != exp_hash:
            raise SealVerificationError(f"hashed evidence file mutated after Step 6: {rel}")

    return {
        "schema_version": SCHEMA_VERSION,
        "seal_mode": SEAL_MODE,
        "run_id": run_id,
        "status": reval_info["status"],
        "reasons": reval_info["reasons"],
        "manifest": manifest_info,
        "detached": detached_info,
        "revalidation": reval_info,
        "step_trace": trace,
    }


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="VartaDB 8-step immutable evidence sealing CLI (Wave 89 Track E)."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_manifest = sub.add_parser("manifest", help="Step 6: Atomically generate SHA256SUMS.txt.")
    p_manifest.add_argument("run_dir", type=pathlib.Path)
    p_manifest.add_argument("--exclude-name", action="append", default=[])
    p_manifest.add_argument("--exclude-prefix", action="append", default=[])
    p_manifest.add_argument("--max-depth", type=int, default=None)

    p_seal = sub.add_parser(
        "seal",
        help="Steps 6-7 (and optional 8): Seal finalized dir and write detached validation outputs.",
    )
    p_seal.add_argument("run_dir", type=pathlib.Path)
    p_seal.add_argument("--run-id", required=True)
    p_seal.add_argument("--status", required=True, choices=VALID_STATUSES)
    p_seal.add_argument("--reason", action="append", default=[])
    p_seal.add_argument("--required-file", action="append", default=[])
    p_seal.add_argument("--exclude-name", action="append", default=[])
    p_seal.add_argument("--exclude-prefix", action="append", default=[])
    p_seal.add_argument("--max-depth", type=int, default=None)
    p_seal.add_argument("--validator-sha256", default=None)
    p_seal.add_argument("--provenance-file", default=None)
    p_seal.add_argument("--revalidate", action="store_true")

    p_reval = sub.add_parser(
        "revalidate",
        help="Step 8: Independent strictly read-only revalidation of a sealed run directory.",
    )
    p_reval.add_argument("run_dir", type=pathlib.Path)
    p_reval.add_argument("--expected-run-id", default=None)
    p_reval.add_argument("--required-file", action="append", default=[])
    p_reval.add_argument("--exclude-name", action="append", default=[])
    p_reval.add_argument("--exclude-prefix", action="append", default=[])
    p_reval.add_argument("--no-require-receipt", action="store_true")
    p_reval.add_argument("--provenance-file", default=None)

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = _build_parser().parse_args(argv)
    if args.command == "manifest":
        res = generate_manifest(
            args.run_dir,
            excluded_names=args.exclude_name,
            excluded_prefixes=args.exclude_prefix,
            max_depth=args.max_depth,
        )
        print(json.dumps(res, indent=2))
        return 0

    if args.command == "seal":
        self_sha = args.validator_sha256 or sha256_file(pathlib.Path(__file__).resolve())
        manifest_info = generate_manifest(
            args.run_dir,
            excluded_names=args.exclude_name,
            excluded_prefixes=args.exclude_prefix,
            max_depth=args.max_depth,
        )
        detached_info = write_detached_outputs(
            args.run_dir,
            run_id=args.run_id,
            status=args.status,
            reasons=args.reason,
            validator_sha256=self_sha,
            primary_provenance_file=args.provenance_file,
        )
        output: Dict[str, Any] = {
            "manifest": manifest_info,
            "detached": detached_info,
        }
        exit_code = 0 if args.status == "PASS" else 1
        if args.revalidate:
            reval_info = revalidate_readonly(
                args.run_dir,
                expected_run_id=args.run_id,
                required_files=args.required_file,
                excluded_names=args.exclude_name,
                excluded_prefixes=args.exclude_prefix,
                require_receipt=True,
                primary_provenance_file=args.provenance_file,
            )
            output["revalidation"] = reval_info
            exit_code = 0 if reval_info["status"] == "PASS" else 1
        print(json.dumps(output, indent=2))
        return exit_code

    if args.command == "revalidate":
        res = revalidate_readonly(
            args.run_dir,
            expected_run_id=args.expected_run_id,
            required_files=args.required_file,
            excluded_names=args.exclude_name,
            excluded_prefixes=args.exclude_prefix,
            require_receipt=not args.no_require_receipt,
            primary_provenance_file=args.provenance_file,
        )
        print(json.dumps(res, indent=2))
        return 0 if res["status"] == "PASS" else 1

    return 2


if __name__ == "__main__":
    sys.exit(main())
