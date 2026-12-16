# VARF Distributed Qualification Preparation (`distributed_prep`)

> **Status:** Test-Only Infrastructure Preparation (`Track D`) — **Zero Production Engine Dependencies**
>
> This directory provides the standalone test-only cluster manifest schema and deterministic fault-schedule generator for future `M16` (`M16-A` and `M16-B..E`) distributed qualification. It does **not** import, link, or modify any crate under `crates/`.

## Files

- [`cluster_manifest_schema.json`](cluster_manifest_schema.json): JSON Schema (Draft 2020-12) for 5-node `2/2/1` shared-nothing test clusters aligned with [ADR-0012](../../../docs/adr/0012-fmc-shared-nothing-consensus-topology.md).
- [`fault_schedule.py`](fault_schedule.py): Deterministic, seeded fault-schedule generator and fail-closed cluster manifest validator covering:
  - Partitions (`partition_symmetric`, `partition_asymmetric`, `partition_minority`, `partition_majority`, `partition_site_c`)
  - Network anomalies (`packet_duplicate`, `packet_delay_reorder`)
  - Process & storage faults (`node_sigkill`, `node_sigterm`, `disk_enospc`, `disk_torn_wal`, `disk_readonly`, `disk_slow_fsync`)
  - Clock skew (`hlc_clock_skew`, both bounded and exceeding `max_hlc_offset_ms`)
  - Consensus churn (`leader_election_churn`)
- [`../tests/test_distributed_prep.py`](../tests/test_distributed_prep.py): Unit tests verifying seed determinism, manifest safety invariants (loopback-only endpoints, isolated storage directories, mandatory `fsync`/AEAD on disk/soak profiles), and tamper detection.

## Safety Invariants (Fail-Closed)

Consistent with [`tools/varf/varf.py`](../varf.py) and [`VartaDB_Testing_Validation_Protocol.md`](../../../VartaDB_Testing_Validation_Protocol.md):
1. **Loopback-Only Endpoints:** Only `127.0.0.1`, `localhost`, and `::1` are accepted.
2. **Isolated Shared-Nothing Directories:** Every node must have a distinct `data_dir` outside the repository's `crates/` tree and root `/`.
3. **No Silent Durability Relaxation:** `cluster`, `soak-24h`, and `soak-72h` manifests must enable `fsync` and `aead_enabled`.

## Example CLI Usage

```sh
python3 tools/varf/distributed_prep/fault_schedule.py \
  --seed 20261216 \
  --duration-secs 300 \
  --profile cluster
```
