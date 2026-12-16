#!/usr/bin/env python3
"""Deterministic fault-schedule generator & cluster manifest validator for M16 prep.

Test-only infrastructure under tools/varf/distributed_prep/ with zero production
engine dependencies. Generates reproducible fault-injection schedules and enforces
VARF safety invariants (loopback-only targets, isolated storage directories, and
mandatory durability/AEAD flags on cluster and soak profiles).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import random
import sys
from typing import Any, Sequence

SCHEMA_VERSION = 1
SUPPORTED_PROFILES = ("sim", "cluster", "soak-24h", "soak-72h")
ALLOWED_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
EXPECTED_SITE_COUNTS = {"site-a": 2, "site-b": 2, "site-c": 1}
DEFAULT_NODE_IDS = ("node-a1", "node-a2", "node-b1", "node-b2", "node-c1")

FAULT_TYPES = (
    "partition_symmetric",
    "partition_asymmetric",
    "partition_minority",
    "partition_majority",
    "partition_site_c",
    "packet_duplicate",
    "packet_delay_reorder",
    "node_sigkill",
    "node_sigterm",
    "disk_enospc",
    "disk_torn_wal",
    "disk_readonly",
    "disk_slow_fsync",
    "hlc_clock_skew",
    "leader_election_churn",
)

EXPECTED_INVARIANTS = {
    "partition_symmetric": "majority_quorum_commits_minority_fails_closed_rpo_0",
    "partition_asymmetric": "fenced_leader_no_split_brain_rpo_0",
    "partition_minority": "minority_refuses_writes_and_linearizable_reads",
    "partition_majority": "total_quorum_loss_halts_writes_fail_closed",
    "partition_site_c": "tie_breaker_isolated_remaining_4_voters_form_3_of_5_quorum",
    "packet_duplicate": "idempotent_raft_2pc_and_cdc_no_duplicate_commit",
    "packet_delay_reorder": "term_and_index_ordering_preserved_no_stale_apply",
    "node_sigkill": "acknowledged_writes_survive_uncommitted_rolled_back",
    "node_sigterm": "graceful_step_down_and_clean_wal_audit_cdc_flush",
    "disk_enospc": "fail_closed_storage_error_no_silent_audit_or_cdc_drop",
    "disk_torn_wal": "checksum_detects_torn_tail_and_recovers_acknowledged_prefix",
    "disk_readonly": "fail_closed_storage_error_without_state_corruption",
    "disk_slow_fsync": "bounded_stall_no_false_commit_before_3_of_5_fsync",
    "hlc_clock_skew": "causal_order_within_bound_or_fail_closed_above_max_offset",
    "leader_election_churn": "stale_leader_fenced_zero_dual_leader_writes",
}

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent.parent


def _canonical_json(obj: Any) -> str:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"))


def compute_schedule_digest(schedule: dict[str, Any]) -> str:
    payload = {
        "schema_version": schedule["schema_version"],
        "profile": schedule["profile"],
        "seed": schedule["seed"],
        "duration_secs": schedule["duration_secs"],
        "node_ids": schedule["node_ids"],
        "events": schedule["events"],
    }
    return hashlib.sha256(_canonical_json(payload).encode("utf-8")).hexdigest()


def build_default_cluster_manifest(
    base_dir: pathlib.Path,
    profile: str = "cluster",
    seed: int = 42,
    base_port: int = 19100,
) -> dict[str, Any]:
    if profile not in SUPPORTED_PROFILES:
        raise ValueError(f"Unsupported profile '{profile}'; expected one of {SUPPORTED_PROFILES}")
    if base_port < 1024 or base_port + 20 > 65535:
        raise ValueError(f"base_port {base_port} out of safe unprivileged range")

    layout = (
        ("node-a1", "site-a"),
        ("node-a2", "site-a"),
        ("node-b1", "site-b"),
        ("node-b2", "site-b"),
        ("node-c1", "site-c"),
    )
    nodes = []
    for idx, (node_id, site) in enumerate(layout):
        nodes.append(
            {
                "node_id": node_id,
                "site": site,
                "role": "durable_voter",
                "host": "127.0.0.1",
                "raft_port": base_port + idx * 2,
                "client_port": base_port + idx * 2 + 1,
                "data_dir": str((base_dir / node_id).resolve()),
            }
        )

    return {
        "schema_version": SCHEMA_VERSION,
        "cluster_id": f"varf-m16-prep-{profile}-{seed}",
        "topology": "2/2/1",
        "profile": profile,
        "seed": seed,
        "durability": {
            "fsync": True,
            "aead_enabled": True,
            "audit_durable_segments": True,
            "cdc_durable_segments": True,
        },
        "hlc": {"max_offset_ms": 500},
        "nodes": nodes,
    }


def validate_cluster_manifest(manifest: dict[str, Any]) -> list[str]:
    """Validate a 2/2/1 test cluster manifest. Returns a list of errors (empty = valid)."""
    errors: list[str] = []
    required_top = ("schema_version", "cluster_id", "topology", "profile", "seed", "durability", "hlc", "nodes")
    for key in required_top:
        if key not in manifest:
            errors.append(f"missing required top-level field '{key}'")
    if errors:
        return errors

    if manifest["schema_version"] != SCHEMA_VERSION:
        errors.append(f"unsupported schema_version: {manifest['schema_version']}")
    if manifest["topology"] != "2/2/1":
        errors.append(f"topology must be '2/2/1', got '{manifest['topology']}'")
    profile = manifest["profile"]
    if profile not in SUPPORTED_PROFILES:
        errors.append(f"unsupported profile '{profile}'")
    if not isinstance(manifest["seed"], int) or manifest["seed"] < 0:
        errors.append("seed must be a non-negative integer")

    durability = manifest["durability"]
    if not isinstance(durability, dict):
        errors.append("durability must be an object")
    else:
        for req_flag in ("fsync", "aead_enabled", "audit_durable_segments", "cdc_durable_segments"):
            if not isinstance(durability.get(req_flag), bool):
                errors.append(f"durability.{req_flag} must be a boolean")
        if profile in ("cluster", "soak-24h", "soak-72h"):
            if not durability.get("fsync", False):
                errors.append(f"profile '{profile}' requires durability.fsync=true")
            if not durability.get("aead_enabled", False):
                errors.append(f"profile '{profile}' requires durability.aead_enabled=true")
            if not durability.get("audit_durable_segments", False):
                errors.append(f"profile '{profile}' requires durability.audit_durable_segments=true")
            if not durability.get("cdc_durable_segments", False):
                errors.append(f"profile '{profile}' requires durability.cdc_durable_segments=true")

    hlc = manifest["hlc"]
    if not isinstance(hlc, dict) or not isinstance(hlc.get("max_offset_ms"), int) or hlc["max_offset_ms"] <= 0:
        errors.append("hlc.max_offset_ms must be a positive integer")

    nodes = manifest["nodes"]
    if not isinstance(nodes, list) or len(nodes) != 5:
        errors.append("nodes must contain exactly 5 durable voters for 2/2/1 topology")
        return errors

    site_counts = {"site-a": 0, "site-b": 0, "site-c": 0}
    seen_ids: set[str] = set()
    seen_ports: set[tuple[str, int]] = set()
    resolved_dirs: list[pathlib.Path] = []
    crates_root = (REPO_ROOT / "crates").resolve()

    for idx, node in enumerate(nodes):
        if not isinstance(node, dict):
            errors.append(f"nodes[{idx}] must be an object")
            continue
        node_id = node.get("node_id")
        if not isinstance(node_id, str) or not node_id:
            errors.append(f"nodes[{idx}].node_id must be a non-empty string")
        elif node_id in seen_ids:
            errors.append(f"duplicate node_id '{node_id}'")
        else:
            seen_ids.add(node_id)

        site = node.get("site")
        if site not in site_counts:
            errors.append(f"nodes[{idx}].site '{site}' invalid; expected site-a/site-b/site-c")
        else:
            site_counts[site] += 1

        if node.get("role") != "durable_voter":
            errors.append(f"nodes[{idx}].role must be 'durable_voter'")

        host = node.get("host")
        if host not in ALLOWED_LOOPBACK_HOSTS:
            errors.append(f"nodes[{idx}].host '{host}' rejected: loopback-only invariant violated")

        for port_field in ("raft_port", "client_port"):
            port = node.get(port_field)
            if not isinstance(port, int) or not (1024 <= port <= 65535):
                errors.append(f"nodes[{idx}].{port_field} '{port}' out of valid range 1024..65535")
            elif isinstance(host, str):
                key = (host, port)
                if key in seen_ports:
                    errors.append(f"duplicate endpoint {host}:{port}")
                seen_ports.add(key)

        raw_dir = node.get("data_dir")
        if not isinstance(raw_dir, str) or len(raw_dir) < 2:
            errors.append(f"nodes[{idx}].data_dir must be a non-empty path")
        else:
            resolved = pathlib.Path(raw_dir).resolve()
            if resolved == pathlib.Path("/") or resolved == REPO_ROOT.resolve():
                errors.append(f"nodes[{idx}].data_dir '{resolved}' cannot be root or repo root")
            if resolved == crates_root or crates_root in resolved.parents:
                errors.append(f"nodes[{idx}].data_dir '{resolved}' cannot reside under crates/")
            for existing in resolved_dirs:
                if resolved == existing or resolved in existing.parents or existing in resolved.parents:
                    errors.append(f"nodes[{idx}].data_dir '{resolved}' overlaps with '{existing}'")
            resolved_dirs.append(resolved)

    if site_counts != EXPECTED_SITE_COUNTS:
        errors.append(f"site distribution {site_counts} does not match 2/2/1 {EXPECTED_SITE_COUNTS}")

    return errors


def assert_valid_cluster_manifest(manifest: dict[str, Any]) -> None:
    errors = validate_cluster_manifest(manifest)
    if errors:
        raise ValueError("Invalid cluster manifest: " + "; ".join(errors))


def _build_fault_params(
    rng: random.Random,
    fault_type: str,
    node_ids: Sequence[str],
    max_hlc_offset_ms: int,
) -> tuple[list[str], dict[str, Any]]:
    n = len(node_ids)
    if fault_type == "partition_symmetric":
        split_at = max(1, min(n - 1, 2))
        side_a = list(node_ids[:split_at])
        side_b = list(node_ids[split_at:])
        return side_a, {"side_a": side_a, "side_b": side_b, "bidirectional_drop": True}
    if fault_type == "partition_asymmetric":
        src, dst = rng.sample(list(node_ids), k=min(2, n))
        return [src, dst], {"drop_from": src, "drop_to": dst, "reverse_allowed": True}
    if fault_type == "partition_minority":
        isolated = [rng.choice(list(node_ids))]
        return isolated, {"isolated_nodes": isolated, "quorum_size": (n // 2) + 1}
    if fault_type == "partition_majority":
        return list(node_ids), {"mutually_isolated": list(node_ids), "quorum_reachable": False}
    if fault_type == "partition_site_c":
        tie_breaker = [node_ids[-1]]
        return tie_breaker, {"isolated_nodes": tie_breaker, "remaining_voters": list(node_ids[:-1])}
    if fault_type == "packet_duplicate":
        target = [rng.choice(list(node_ids))]
        return target, {"duplication_factor": rng.randint(2, 5)}
    if fault_type == "packet_delay_reorder":
        target = [rng.choice(list(node_ids))]
        return target, {"min_delay_ms": 10, "max_delay_ms": rng.randint(80, 250), "reorder_probability": 0.35}
    if fault_type in ("node_sigkill", "node_sigterm"):
        target = [rng.choice(list(node_ids))]
        return target, {"signal": "SIGKILL" if fault_type == "node_sigkill" else "SIGTERM", "restart_after_ms": rng.randint(1500, 6000)}
    if fault_type == "disk_enospc":
        target = [rng.choice(list(node_ids))]
        return target, {"injected_errno": "ENOSPC", "scope": "wal_audit_cdc"}
    if fault_type == "disk_torn_wal":
        target = [rng.choice(list(node_ids))]
        return target, {"truncate_tail_bytes": rng.randint(8, 128)}
    if fault_type == "disk_readonly":
        target = [rng.choice(list(node_ids))]
        return target, {"chmod_mode": "0444"}
    if fault_type == "disk_slow_fsync":
        target = [rng.choice(list(node_ids))]
        return target, {"fsync_delay_ms": rng.randint(200, 2000)}
    if fault_type == "hlc_clock_skew":
        target = [rng.choice(list(node_ids))]
        exceed_bound = rng.random() < 0.35
        skew_ms = (
            max_hlc_offset_ms + rng.randint(50, 500)
            if exceed_bound
            else rng.randint(10, max(15, max_hlc_offset_ms - 10))
        )
        sign = rng.choice((-1, 1))
        return target, {
            "skew_ms": sign * skew_ms,
            "exceeds_max_offset": exceed_bound,
            "max_hlc_offset_ms": max_hlc_offset_ms,
        }
    if fault_type == "leader_election_churn":
        return list(node_ids), {"forced_elections": rng.randint(2, 5), "interval_ms": rng.randint(1500, 4000)}
    raise ValueError(f"Unhandled fault_type: {fault_type}")


def generate_fault_schedule(
    seed: int,
    duration_secs: int,
    profile: str = "cluster",
    node_ids: Sequence[str] | None = None,
    max_hlc_offset_ms: int = 500,
) -> dict[str, Any]:
    """Generate a deterministic, reproducible fault-injection schedule."""
    if not isinstance(seed, int) or seed < 0:
        raise ValueError("seed must be a non-negative integer")
    if not isinstance(duration_secs, int) or duration_secs <= 0:
        raise ValueError("duration_secs must be a positive integer")
    if profile not in SUPPORTED_PROFILES:
        raise ValueError(f"Unsupported profile '{profile}'; expected one of {SUPPORTED_PROFILES}")
    if max_hlc_offset_ms <= 0:
        raise ValueError("max_hlc_offset_ms must be positive")

    nodes = list(node_ids) if node_ids is not None else list(DEFAULT_NODE_IDS)
    if len(nodes) < 3 or len(set(nodes)) != len(nodes):
        raise ValueError("node_ids must contain at least 3 unique node identifiers")

    rng = random.Random(seed)
    total_ms = duration_secs * 1000
    cadence_ms = {
        "sim": 2_000,
        "cluster": 10_000,
        "soak-24h": 15 * 60 * 1000,
        "soak-72h": 10 * 60 * 1000,
    }[profile]

    events: list[dict[str, Any]] = []
    # Guarantee deterministic coverage of core fault classes when duration permits.
    num_slots = max(1, total_ms // cadence_ms)
    fault_pool = list(FAULT_TYPES)
    rng.shuffle(fault_pool)

    for idx in range(num_slots):
        fault_type = fault_pool[idx % len(fault_pool)] if idx < len(fault_pool) else rng.choice(FAULT_TYPES)
        slot_start = idx * cadence_ms
        jitter_cap = max(1, min(cadence_ms // 3, total_ms - slot_start - 1))
        start_ms = slot_start + rng.randint(0, jitter_cap)
        max_dur = max(100, min(cadence_ms // 2, total_ms - start_ms))
        dur_ms = rng.randint(min(500, max_dur), max_dur)
        targets, params = _build_fault_params(rng, fault_type, nodes, max_hlc_offset_ms)
        events.append(
            {
                "event_id": f"flt-{idx + 1:05d}",
                "fault_type": fault_type,
                "start_ms": start_ms,
                "duration_ms": dur_ms,
                "targets": targets,
                "params": params,
                "expected_invariant": EXPECTED_INVARIANTS[fault_type],
            }
        )

    events.sort(key=lambda e: (e["start_ms"], e["event_id"]))
    schedule: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "profile": profile,
        "seed": seed,
        "duration_secs": duration_secs,
        "node_ids": nodes,
        "events": events,
    }
    schedule["schedule_sha256"] = compute_schedule_digest(schedule)
    return schedule


def verify_fault_schedule(schedule: dict[str, Any]) -> list[str]:
    """Verify structural integrity and SHA-256 digest of a fault schedule."""
    errors: list[str] = []
    for key in ("schema_version", "profile", "seed", "duration_secs", "node_ids", "events", "schedule_sha256"):
        if key not in schedule:
            errors.append(f"missing required field '{key}'")
    if errors:
        return errors

    if schedule["profile"] not in SUPPORTED_PROFILES:
        errors.append(f"unsupported profile '{schedule['profile']}'")
    if not isinstance(schedule["events"], list) or not schedule["events"]:
        errors.append("events must be a non-empty list")
        return errors

    prev_start = -1
    for idx, ev in enumerate(schedule["events"]):
        if ev.get("fault_type") not in FAULT_TYPES:
            errors.append(f"events[{idx}] unknown fault_type '{ev.get('fault_type')}'")
        start_ms = ev.get("start_ms")
        if not isinstance(start_ms, int) or start_ms < 0 or start_ms < prev_start:
            errors.append(f"events[{idx}] non-monotonic or invalid start_ms '{start_ms}'")
        else:
            prev_start = start_ms

    expected_sha = compute_schedule_digest(schedule)
    if schedule.get("schedule_sha256") != expected_sha:
        errors.append("schedule_sha256 mismatch")

    return errors


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="VARF M16-prep deterministic fault schedule generator")
    parser.add_argument("--seed", type=int, default=20261216, help="64-bit deterministic PRNG seed")
    parser.add_argument("--duration-secs", type=int, default=120, help="Schedule duration in seconds")
    parser.add_argument("--profile", choices=SUPPORTED_PROFILES, default="cluster", help="Execution profile")
    parser.add_argument("--out", type=pathlib.Path, default=None, help="Optional output JSON path")
    parser.add_argument("--validate-manifest", type=pathlib.Path, default=None, help="Validate a cluster manifest JSON")
    args = parser.parse_args(argv)

    if args.validate_manifest is not None:
        manifest = json.loads(args.validate_manifest.read_text(encoding="utf-8"))
        errs = validate_cluster_manifest(manifest)
        if errs:
            for err in errs:
                print(f"ERROR: {err}", file=sys.stderr)
            return 1
        print("Cluster manifest validation: PASS")
        return 0

    schedule = generate_fault_schedule(
        seed=args.seed,
        duration_secs=args.duration_secs,
        profile=args.profile,
    )
    rendered = json.dumps(schedule, indent=2) + "\n"
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
