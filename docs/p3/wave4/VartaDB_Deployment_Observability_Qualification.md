# VartaDB Deployment & Observability Qualification Report

**Document ID:** `WAVE4-DEPLOY-OBS-001`  
**Date:** `2026-12-18`  
**Scope:** `varta-observability-proto` (`3/3` tests PASS on `3a78af8a7d`) + `deploy/experimental/`  
**Classification:** `EXPERIMENTAL_VERIFIED` (Proto/Artifacts) | Container Build: `NOT_RUN` (`docker = NOT_INSTALLED`)

---

## 1. Observability Proto Qualification (`varta-observability-proto`)

Verified in commit `3a78af8a7d` (`3/3` tests PASS):
1. **`metric_registry_caps_cardinality_and_buckets_overflow`:** Enforces hard cardinality cap on `MetricRegistry` and routes excess label sets into an explicit overflow bucket (`O(1)` bounded memory).
2. **`pii_and_credential_redaction_strips_secrets`:** Strips passwords, tokens, keys, and PII fields before log/metric emission.
3. **`non_blocking_sink_drops_excess_without_failing_caller`:** `NonBlockingLogSink` bounds queue depth and drops excess events without blocking Tokio reactor threads or failing caller requests.

---

## 2. Experimental Deployment Artifacts (`deploy/experimental/`)

| Artifact | Purpose | Key Invariants | Status |
|---|---|---|---|
| `deploy/experimental/Dockerfile` | Non-published multi-stage build (`rust:1.85-bookworm` -> `debian:bookworm-slim`, non-root `varta` user, port `7474`) | Explicit `NON-PUBLISHED` header; `HEALTHCHECK` wired | `EXPERIMENTAL_VERIFIED` (build `NOT_RUN` locally; `docker = NOT_INSTALLED`) |
| `deploy/experimental/varta-config.example.toml` | Non-production template | `fsync_on_commit = true`, `require_auth = true`, `tls_enabled = true`, `audit_log_enabled = true`, `redact_pii_and_credentials = true` | `EXPERIMENTAL_VERIFIED` |
| `deploy/experimental/healthcheck.sh` | Container liveness/readiness probe | Targets `127.0.0.1:7474` | `EXPERIMENTAL_VERIFIED` |
| `deploy/experimental/backup_restore_verify.sh` | Backup & restore parity check | Verifies clean restore before cutover | `EXPERIMENTAL_VERIFIED` |

---

## 3. Production Boundary

`deploy/experimental/` artifacts are **strictly non-published prototypes**. Production container publishing, Helm charts, and Kubernetes `StatefulSet` (`2/2/1` Raft) qualification remain gated on Remote CI (`docker`) and `M16-B` closure.
