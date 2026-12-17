# M16-A Raft-rs Performance Diagnostics (Section 10)

- **Candidate SHA:** `fc91351d3b63a01cf38b137a22d7f0b9f3780354` (superseded baseline: `1242b28923bce36b10af8f5ae7015fd82b8a100b`)
- **Hardware / OS:** Apple Silicon (`arm64`), macOS `Darwin` (APFS with `F_FULLFSYNC` / `sync_all()`)
- **Profile:** `--release` (`opt-level = 3`), `3N` & `5N` clusters with `mTLS` (`rustls` + `Ed25519`) and `XChaCha20-Poly1305` AEAD WAL/Meta persistence.

---

## 1. Historical Baseline & Root-Cause Investigation of ~70 ms Sequential Latency

- **Historical Single-Client Baseline (`a263ba6`, 250 sequential ops):** `13.84`, `13.92`, `13.13` TPS (`p50 = 65.87–70.39 ms`).
- **Instrumented Root Cause (`1242b28`, 80 sequential ops on `clients=1`):**
  - Observed `leader_fsyncs = 240` for `80` ops (**3 `fsync`s per single proposal** on the leader):
    1. `storage.append_and_persist` -> WAL `f.sync_all()`
    2. `storage.append_and_persist` -> `persist_meta_locked()` (`temp -> sync_all -> rename -> dir.sync_all`)
    3. `storage.set_applied_and_sm_state` -> `persist_meta_locked()` (`temp -> sync_all -> rename -> dir.sync_all`)
  - Instrumented stage timings on `clients=1`: `wal_persist_us = 2.02–2.12s` + `sm_apply_us = 1.83–1.85s` = **~84.5% of total wall time (`4.56–4.66s`)** is synchronous APFS `fsync` + directory sync overhead, plus `2ms` actor loop poll interval.
  - **Durability Preservation:** No `fsync` was weakened in `M16-A`. Future group-commit/pipelined `Ready` optimization (combining `HardState` + `applied_index` metadata flush or batching `WAL` + `meta` without sacrificing `RPO=0`) is deferred to a separate reviewed optimization milestone.

---

## 2. Controlled Multi-Client, `3N`/`5N`, and `ReadIndex` Matrix (3 Repetitions Each)

| Profile (`voters` / `workload` / `clients`) | Rep 1 TPS | Rep 2 TPS | Rep 3 TPS | Mean TPS | `p50` (ms) | `p95` (ms) | `p99` (ms) | `p99.9` (ms) | Leader `fsync`s | RSS (KiB) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `3N` / `write` / `1` | 17.56 | 17.17 | 17.16 | **17.30** | 56.9–58.1 | 66.1–75.5 | 74.9–94.5 | 74.9–94.5 | 240 / 80 ops | 15,584–18,384 |
| `3N` / `write` / `4` | 37.18 | 25.96 | 70.61 | **44.58** | 55.6–156.9 | 76.8–206.8 | 76.8–206.8 | 76.8–206.8 | 60–104 / 80 ops | 16,080–17,856 |
| `3N` / `write` / `8` | 94.14 | 139.38 | 140.43 | **124.65** | 56.9–61.6 | 65.9–127.0 | 65.9–135.3 | 65.9–135.3 | 30–44 / 80 ops | 14,864–15,392 |
| `3N` / `write` / `16` | 275.86 | 280.89 | 280.51 | **279.09** | 56.8–58.0 | 61.0–71.9 | 61.0–71.9 | 61.0–71.9 | 15 / 80 ops | 12,336–13,808 |
| `3N` / `write` / `32` | 598.08 | 285.68 | 285.94 | **389.90** | 53.0–114.3 | 59.1–129.1 | 59.5–129.5 | 59.5–129.5 | 12–23 / 128 ops | 15,360–18,048 |
| `3N` / `write` / `64` | 394.59 | 494.21 | 789.19 | **559.33** | 78.9–170.9 | 113.0–188.9 | 113.0–192.9 | 113.0–192.9 | 15–31 / 256 ops | 21,568–24,992 |
| `3N` / `write` / `128` | 638.31 | 1074.31 | 694.59 | **802.40** | 120.0–186.1 | 131.2–270.9 | 131.2–270.9 | 131.2–270.9 | 24–35 / 512 ops | 34,240–42,192 |
| `5N` / `write` / `8` | 43.91 | 97.78 | 91.23 | **77.64** | 87.0–185.0 | 92.0–271.8 | 92.0–271.8 | 92.0–271.8 | 30–35 / 80 ops | 16,752–20,032 |
| `3N` / `read` (`ReadIndex`) / `8` | 1115.65 | 1192.96 | 1206.43 | **1171.68** | 5.1 | 7.9–10.0 | 28.6–35.3 | 28.6–35.3 | 1 / 200 ops | 8,032–8,544 |

## 3. Final Candidate `fc91351` 27-Run Regression Summary (Track H)

All 27 runs on `fc91351` completed with `0` errors (`artifacts/m16a_qual/bench_matrix_final.log`):
- `3N / write / 1 client`: `11.30 / 11.84 / 12.24` TPS (`p50 = 69.2–79.1 ms`, `240` leader `fsync`s/80 ops; no regression vs safety invariants)
- `3N / write / 64 clients`: `1,053.40 / 498.98 / 433.83` TPS (`mean = 662.07` TPS, peak `1,053.40` TPS)
- `3N / write / 128 clients`: `524.76 / 565.88 / 595.68` TPS (`mean = 562.11` TPS)
- `5N / write / 8 clients`: `47.43 / 96.87 / 62.75` TPS (`mean = 69.02` TPS)
- `3N / read (ReadIndex) / 8 clients`: `1,109.74 / 1,239.29 / 1,508.14` TPS (`mean = 1,285.72` TPS, `p50 = 5.0–7.5 ms`)
