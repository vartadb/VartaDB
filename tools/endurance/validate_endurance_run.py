#!/usr/bin/env python3
"""Strict external acceptance validator for VartaDB G10 endurance runs (Wave 88 Track I).

Never modifies frozen RC12, wave7_endurance_soak, or any file in the validated run directory.
Validates all mandatory acceptance criteria and enforces two-phase seal immutability so:
  - exit_code=0 alone can never emit PASS, and
  - any unsealed post-hoc mutation of provenance.txt (including appended VALIDATION_STATUS=
    lines or lines after finished_at=) fails closed.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import pathlib
import sys
from typing import Dict, Iterable, List, Optional, Tuple

VALID_STATUSES = ("PASS", "FAIL", "PARTIAL", "INTERRUPTED")
MANDATORY_SEALED_FILES = (
    "provenance.txt",
    "exit_code",
    "soak.log",
    "metrics.jsonl",
    "ack_ledger.csv",
    "post_inspect.log",
)


def _sha256_file(path: pathlib.Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _normalize_rel_path(raw: str) -> Optional[str]:
    rel = raw.strip()
    if rel.startswith("*"):
        rel = rel[1:]
    while rel.startswith("./"):
        rel = rel[2:]
    if not rel:
        return None
    p = pathlib.PurePosixPath(rel)
    if p.is_absolute() or ".." in p.parts:
        return None
    return p.as_posix()


def _parse_provenance(prov_text: str) -> Tuple[Dict[str, str], List[str]]:
    """Parse key=value lines from provenance.txt and detect unsealed post-hoc mutations."""
    kv: Dict[str, str] = {}
    issues: List[str] = []
    seen_finished_at = False
    finished_at_count = 0

    for lineno, raw_line in enumerate(prov_text.splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        if line.startswith("VALIDATION_STATUS="):
            issues.append(
                f"unsealed post-hoc mutation in provenance.txt line {lineno}: VALIDATION_STATUS appended"
            )
            continue
        if seen_finished_at:
            issues.append(
                f"unsealed post-hoc mutation in provenance.txt line {lineno}: unexpected content after finished_at"
            )
            continue
        if "=" not in line:
            issues.append(f"malformed provenance.txt line {lineno}: missing '='")
            continue
        if line.startswith("finished_at="):
            finished_at_count += 1
            seen_finished_at = True
            for token in line.split():
                if "=" in token:
                    k, v = token.split("=", 1)
                    if k in kv:
                        issues.append(f"duplicate provenance.txt key: {k}")
                    kv[k] = v
            continue
        k, v = line.split("=", 1)
        if k in kv:
            issues.append(f"duplicate provenance.txt key: {k}")
        kv[k] = v

    if finished_at_count > 1:
        issues.append(f"multiple finished_at entries in provenance.txt ({finished_at_count})")
    return kv, issues


def validate_run(
    run_dir: pathlib.Path,
    expected_source_sha: str,
    expected_bin_sha: str,
    required_duration_secs: float,
    max_gap_secs: float = 120.0,
    expected_sum: int = 100000,
    require_checksums: bool = True,
    excluded_checksum_names: Iterable[str] = ("master.key",),
    excluded_checksum_prefixes: Iterable[str] = (),
) -> dict:
    reasons: List[str] = []
    status = "PASS"
    excluded_names = set(excluded_checksum_names)
    excluded_prefixes = tuple(excluded_checksum_prefixes)

    def fail(msg: str, kind: str = "FAIL") -> None:
        nonlocal status
        reasons.append(f"{kind}:{msg}")
        if kind == "FAIL" or (status == "PASS" and kind in ("INTERRUPTED", "PARTIAL")):
            status = kind
        elif kind == "INTERRUPTED" and status == "PARTIAL":
            status = "INTERRUPTED"

    run_dir_resolved = run_dir.resolve()
    prov_kv: Dict[str, str] = {}
    prov_sha: Optional[str] = None
    sums_sha: Optional[str] = None

    # 1. Provenance & post-hoc mutation check
    prov_p = run_dir / "provenance.txt"
    if not prov_p.exists():
        fail("missing provenance.txt")
    else:
        prov_bytes = prov_p.read_bytes()
        prov_sha = hashlib.sha256(prov_bytes).hexdigest()
        prov_text = prov_bytes.decode("utf-8", errors="replace")
        prov_kv, prov_issues = _parse_provenance(prov_text)
        for issue in prov_issues:
            fail(issue)
        if prov_kv.get("source_sha") != expected_source_sha:
            fail("source_sha mismatch")
        if prov_kv.get("binary_sha256") != expected_bin_sha:
            fail("binary_sha256 mismatch")

    # 2. Exit code check
    ec_p = run_dir / "exit_code"
    if not ec_p.exists():
        fail("exit_code=MISSING")
    else:
        ec_val = ec_p.read_text(encoding="utf-8", errors="replace").strip()
        if ec_val != "0":
            fail(f"exit_code={ec_val}")

    # 3. Soak final summary check
    soak_p = run_dir / "soak.log"
    summary: Optional[dict] = None
    if not soak_p.exists():
        fail("missing soak.log")
    else:
        for line in soak_p.read_text(encoding="utf-8", errors="replace").splitlines():
            ls = line.strip()
            if ls.startswith("{"):
                try:
                    obj = json.loads(ls)
                    if isinstance(obj, dict) and obj.get("kind") == "summary":
                        summary = obj
                except Exception:
                    pass
        if summary is None:
            fail("missing final summary JSON")
        else:
            errors = summary.get("errors")
            if isinstance(errors, bool) or not isinstance(errors, int) or errors != 0:
                fail(f"transaction errors={errors}")
            if summary.get("invariant_preserved") is not True:
                fail(f"invariant_preserved={summary.get('invariant_preserved')}")
            dur_raw = summary.get("duration_secs", 0.0)
            if isinstance(dur_raw, bool) or not isinstance(dur_raw, (int, float)) or not math.isfinite(float(dur_raw)):
                fail(f"invalid duration_secs={dur_raw}")
            else:
                dur = float(dur_raw)
                if dur < required_duration_secs - 1.0:
                    fail(f"incomplete duration_secs={dur} < {required_duration_secs}", kind="PARTIAL")

    # 4. Host heartbeat continuity check (metrics.jsonl)
    met_p = run_dir / "metrics.jsonl"
    max_observed_gap = 0.0
    if not met_p.exists():
        fail("missing metrics.jsonl")
    else:
        prev_t: Optional[datetime.datetime] = None
        sample_count = 0
        parse_failed = False
        for lineno, line in enumerate(met_p.read_text(encoding="utf-8", errors="replace").splitlines(), start=1):
            if not line.strip():
                continue
            try:
                obj = json.loads(line)
                if not isinstance(obj, dict) or not isinstance(obj.get("ts"), str):
                    raise ValueError("missing string ts")
                t = datetime.datetime.fromisoformat(obj["ts"].replace("Z", "+00:00"))
            except Exception as exc:
                fail(f"invalid metrics.jsonl line {lineno}: {exc}")
                parse_failed = True
                break
            sample_count += 1
            if prev_t is not None:
                gap = (t - prev_t).total_seconds()
                if gap < 0:
                    fail(f"non-monotonic metrics.jsonl timestamp at line {lineno}: gap={gap:.0f}s")
                elif gap > max_observed_gap:
                    max_observed_gap = gap
            prev_t = t
        if not parse_failed:
            if sample_count == 0:
                fail("empty metrics.jsonl")
            elif max_observed_gap > max_gap_secs:
                fail(f"host heartbeat gap={max_observed_gap:.0f}s > {max_gap_secs:.0f}s", kind="INTERRUPTED")

    # 5. Ack ledger monotonic + aggregate invariant check
    ack_p = run_dir / "ack_ledger.csv"
    if not ack_p.exists():
        fail("missing ack_ledger.csv")
    else:
        rows: List[Tuple[int, ...]] = []
        parse_failed = False
        for lineno, line in enumerate(ack_p.read_text(encoding="utf-8", errors="replace").splitlines(), start=1):
            stripped = line.strip()
            if not stripped:
                continue
            try:
                parts = tuple(int(x.strip()) for x in stripped.split(","))
                if len(parts) < 2:
                    raise ValueError("expected at least 2 integer columns")
            except Exception as exc:
                fail(f"invalid ack_ledger.csv line {lineno}: {exc}")
                parse_failed = True
                break
            rows.append(parts)
        if not parse_failed:
            if not rows:
                fail("empty ack_ledger.csv")
            else:
                if not all(rows[i][0] > rows[i - 1][0] for i in range(1, len(rows))):
                    fail("ack_ledger.csv ops not strictly monotonic")
                if not all(r[1] == expected_sum for r in rows):
                    fail(f"ack_ledger.csv aggregate sum != {expected_sum}")
                if summary is not None:
                    summary_ops = summary.get("ops")
                    if isinstance(summary_ops, bool) or not isinstance(summary_ops, int):
                        fail(f"invalid summary ops={summary_ops}")
                    elif rows[-1][0] != summary_ops:
                        fail(f"ack_ledger final ops={rows[-1][0]} != summary ops={summary_ops}")

    # 6. Encrypted reopen check (post_inspect.log)
    insp_p = run_dir / "post_inspect.log"
    if not insp_p.exists():
        fail("missing post_inspect.log")
    else:
        itxt = insp_p.read_text(encoding="utf-8", errors="replace")
        if "manifest_version=" not in itxt or "encrypted=true" not in itxt or "INSPECT_FALLBACK" in itxt:
            fail(f"encrypted reopen verification failed: {itxt.strip()[:120]}")

    # 7. Checksum manifest verification (Phase 1 immutable seal)
    if require_checksums:
        sums_p = run_dir / "SHA256SUMS.txt"
        if not sums_p.exists():
            fail("missing SHA256SUMS.txt")
        else:
            sums_bytes = sums_p.read_bytes()
            sums_sha = hashlib.sha256(sums_bytes).hexdigest()
            seen_rel = set()
            for lineno, line in enumerate(sums_bytes.decode("utf-8", errors="replace").splitlines(), start=1):
                if not line.strip():
                    continue
                parts = line.split(None, 1)
                if len(parts) != 2:
                    fail(f"malformed SHA256SUMS.txt line {lineno}")
                    continue
                exp_h, raw_rel = parts
                if len(exp_h) != 64 or any(c not in "0123456789abcdefABCDEF" for c in exp_h):
                    fail(f"invalid checksum digest in SHA256SUMS.txt line {lineno}")
                    continue
                rel = _normalize_rel_path(raw_rel)
                if rel is None:
                    fail(f"unsafe path in SHA256SUMS.txt line {lineno}: {raw_rel!r}")
                    continue
                if rel in seen_rel:
                    fail(f"duplicate path in SHA256SUMS.txt: {rel}")
                    continue
                seen_rel.add(rel)
                if pathlib.PurePosixPath(rel).name in excluded_names:
                    continue
                if any(rel.startswith(pfx) for pfx in excluded_prefixes):
                    continue
                fp = (run_dir_resolved / rel).resolve()
                try:
                    fp.relative_to(run_dir_resolved)
                except ValueError:
                    fail(f"checksum path escapes run directory: {rel}")
                    continue
                if not fp.exists() or not fp.is_file():
                    fail(f"checksum missing file: {rel}")
                else:
                    act_h = _sha256_file(fp)
                    if act_h != exp_h.lower():
                        fail(f"checksum mismatch: {rel}")

            for mandatory in MANDATORY_SEALED_FILES:
                if mandatory not in seen_rel:
                    fail(f"SHA256SUMS.txt missing mandatory file: {mandatory}")

    # 8. Phase 2 validation output compatibility & cross-binding verification (if present)
    val_res_p = run_dir / "validation_result.json"
    val_res_obj: Optional[dict] = None
    val_res_sha: Optional[str] = None
    if val_res_p.exists():
        vr_bytes = val_res_p.read_bytes()
        val_res_sha = hashlib.sha256(vr_bytes).hexdigest()
        try:
            parsed = json.loads(vr_bytes.decode("utf-8"))
            if (
                not isinstance(parsed, dict)
                or parsed.get("status") not in VALID_STATUSES
                or not isinstance(parsed.get("reasons"), list)
            ):
                raise ValueError("unexpected validation_result.json schema")
            val_res_obj = parsed
            if parsed["status"] != "PASS":
                fail(f"recorded validation_result.json status={parsed['status']}")
        except Exception as exc:
            fail(f"corrupt validation_result.json: {exc}")

    val_status_p = run_dir / "validation_status.txt"
    val_status_txt: Optional[str] = None
    val_status_sha: Optional[str] = None
    if val_status_p.exists():
        vs_bytes = val_status_p.read_bytes()
        val_status_sha = hashlib.sha256(vs_bytes).hexdigest()
        val_status_txt = vs_bytes.decode("utf-8", errors="replace").strip()
        if val_status_txt not in VALID_STATUSES:
            fail(f"invalid validation_status.txt value={val_status_txt!r}")
        elif val_res_obj is not None and val_res_obj.get("status") != val_status_txt:
            fail(
                f"validation_status.txt ({val_status_txt}) disagrees with "
                f"validation_result.json ({val_res_obj.get('status')})"
            )

    receipt_p = run_dir / "validation_receipt.json"
    if receipt_p.exists():
        try:
            receipt = json.loads(receipt_p.read_text(encoding="utf-8"))
            if not isinstance(receipt, dict):
                raise ValueError("receipt must be a JSON object")
        except Exception as exc:
            fail(f"corrupt validation_receipt.json: {exc}")
        else:
            rec_status = receipt.get("status")
            if rec_status not in VALID_STATUSES:
                fail(f"invalid validation_receipt.json status={rec_status!r}")
            elif val_status_txt is not None and rec_status != val_status_txt:
                fail(
                    f"validation_receipt.json status ({rec_status}) disagrees with "
                    f"validation_status.txt ({val_status_txt})"
                )
            elif val_res_obj is not None and rec_status != val_res_obj.get("status"):
                fail(
                    f"validation_receipt.json status ({rec_status}) disagrees with "
                    f"validation_result.json ({val_res_obj.get('status')})"
                )
            if prov_kv.get("run_id") and receipt.get("run_id") != prov_kv.get("run_id"):
                fail("validation_receipt.json run_id mismatch")
            if sums_sha is not None and receipt.get("sha256sums_sha256") != sums_sha:
                fail("validation_receipt.json sha256sums_sha256 mismatch")
            if prov_sha is not None and receipt.get("provenance_sha256") != prov_sha:
                fail("validation_receipt.json provenance_sha256 mismatch")
            if val_res_sha is not None and receipt.get("validation_result_sha256") != val_res_sha:
                fail("validation_receipt.json validation_result_sha256 mismatch")
            if val_status_sha is not None and receipt.get("validation_status_sha256") != val_status_sha:
                fail("validation_receipt.json validation_status_sha256 mismatch")

    return {
        "schema_version": 2,
        "status": status,
        "max_gap_secs": max_observed_gap,
        "reasons": reasons,
        "provenance_sha256": prov_sha,
        "sha256sums_sha256": sums_sha,
    }


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Strict external acceptance validator for VartaDB endurance runs."
    )
    parser.add_argument("run_dir", type=pathlib.Path)
    parser.add_argument("expected_source_sha")
    parser.add_argument("expected_bin_sha")
    parser.add_argument("required_duration_secs", type=float)
    parser.add_argument("--max-gap-secs", type=float, default=120.0)
    parser.add_argument("--expected-sum", type=int, default=100000)
    parser.add_argument(
        "--no-require-checksums",
        action="store_true",
        help="Skip SHA256SUMS.txt verification (not recommended for acceptance).",
    )
    parser.add_argument(
        "--exclude-name",
        action="append",
        default=[],
        help="Filename to exclude from SHA256SUMS.txt verification (master.key is always excluded).",
    )
    parser.add_argument(
        "--exclude-prefix",
        action="append",
        default=[],
        help="Relative path prefix to exclude from SHA256SUMS.txt verification.",
    )
    return parser


def main(argv: Optional[List[str]] = None) -> int:
    args = _build_parser().parse_args(argv)
    excluded_names = ("master.key",) + tuple(args.exclude_name)
    res = validate_run(
        run_dir=args.run_dir,
        expected_source_sha=args.expected_source_sha,
        expected_bin_sha=args.expected_bin_sha,
        required_duration_secs=args.required_duration_secs,
        max_gap_secs=args.max_gap_secs,
        expected_sum=args.expected_sum,
        require_checksums=not args.no_require_checksums,
        excluded_checksum_names=excluded_names,
        excluded_checksum_prefixes=tuple(args.exclude_prefix),
    )
    print(json.dumps(res, indent=2))
    return 0 if res["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
