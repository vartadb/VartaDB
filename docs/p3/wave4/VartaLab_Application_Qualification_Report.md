# VartaLab Application Qualification Report

**Document ID:** `WAVE4-VARTALAB-001`  
**Date:** `2026-12-18`  
**Crate Scope:** `crates/vartalab` (`profiles.rs` + `varta-engine-adapter` on `3a78af8a7d`)  
**Classification:** `EXPERIMENTAL_VERIFIED` (`9/9` profiles verified via `varta-engine-adapter`)

---

## 1. Nine-Profile Qualification Matrix (`ProfileKind::ALL`)

All **9** `VartaLab` profiles execute end-to-end against real `varta-core` via `varta-engine-adapter`, including bad-auth rejection (`assert_bad_auth_rejected`), reopen row-count durability (`assert_reopen_row_count`), and p50/p95/p99 latency accounting:

| # | `ProfileKind` | Workload Pattern | Engine Path | Status |
|---|---|---|---|---|
| 1 | `GoRestApi` | REST CRUD, token lookup, pagination | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 2 | `DigitalSignage` | Playlist scheduling, device heartbeats, media metadata | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 3 | `SocialPlatform` | User graph, posts, timeline fan-out reads | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 4 | `Ecommerce` | Catalog, cart, inventory decrement, order commit | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 5 | `BankingLedger` | Double-entry transfers, conservation invariant, SSI | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 6 | `PostgresOrm` | ORM-style parameterized CRUD + relation joins | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 7 | `PhpMysql` | Session-heavy web reads/writes + prepared bindings | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 8 | `BiReporting` | Multi-table analytical aggregations & `GROUP BY` | `varta-engine-adapter` (`varta-core`) | `EXPERIMENTAL_VERIFIED` |
| 9 | `RedisCache` | Key-value TTL, eviction, and DB-isolation checks | `varta-cache-proto` (decoupled) | `EXPERIMENTAL_VERIFIED` |

---

## 2. Scale Boundary Disclaimer

- **Local (`S-1G` / unit harness):** `EXPERIMENTAL_VERIFIED` via `vartalab` (`1` integration test executing `run_all_profiles`).
- **Large Scale (`S-10G`, `S-100G`, `S-1T`, `24h`/`72h`):** **`NOT_RUN`** locally (`3.4 GiB` free disk); offloaded to Remote CI.
