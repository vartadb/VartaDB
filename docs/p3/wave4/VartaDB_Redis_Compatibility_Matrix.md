# VartaDB Redis (VartaCache) Compatibility Matrix

**Document ID:** `WAVE4-REDIS-001`  
**Date:** `2026-12-18`  
**Crate Scope:** `varta-cache-proto` (`10/10` proto tests PASS on `3a78af8a7d`)  
**Overall Classification:** `EXPERIMENTAL_PARTIAL` | **Local `redis-cli` Binary:** `NOT_INSTALLED` (`E2E = NOT_RUN`)

---

## 1. Architectural Boundary

`VartaCache` (`varta-cache-proto`) is **strictly decoupled** from `varta-storage` (`VDBS` v2) and `varta-txn` WAL/MVCC paths. Cache mutations never bypass DB authorization or pollute transactional WAL state.

---

## 2. RESP & Command Compatibility Matrix

| Capability | Details | Classification | Evidence / Gap |
|---|---|---|---|
| **RESP2 Framing** | Simple Strings, Errors, Integers, Bulk Strings, Arrays, inline commands | `EXPERIMENTAL_VERIFIED` | `10/10` `varta-cache-proto` tests PASS |
| **Core Commands** | `PING`, `ECHO`, `AUTH`, `SELECT`, `GET`, `SET`, `DEL`, `EXISTS`, `INCR`, `DECR`, `EXPIRE`, `TTL`, `FLUSHDB` | `EXPERIMENTAL_VERIFIED` | Covered in `varta-cache-proto` unit/integration tests |
| **TTL & Eviction** | Passive/active TTL expiration, bounded memory LRU eviction | `EXPERIMENTAL_VERIFIED` | Verified in `varta-cache-proto` |
| **Persistence** | Optional isolated snapshot persistence (decoupled from DB WAL) | `EXPERIMENTAL_PARTIAL` | Experimental snapshot format; AOF/RDB parity not implemented |
| **DB Isolation** | Strict logical DB index isolation (`SELECT 0..15`) | `EXPERIMENTAL_VERIFIED` | Enforced per-namespace in `varta-cache-proto` |
| **RESP3 Protocol** | `HELLO 3`, Push frames, Maps, Sets, Attributes | `NOT_IMPLEMENTED` | RESP2 only |
| **Pub/Sub & Streams** | `PUBLISH`, `SUBSCRIBE`, `PSUBSCRIBE`, `XADD`, `XREAD` | `NOT_IMPLEMENTED` | Planned for post-Wave 4 cache expansion |
| **Lua / Cluster** | `EVAL`, `EVALSHA`, `CLUSTER SLOTS`, `MOVED`/`ASK` | `NOT_IMPLEMENTED` | Out of scope for `varta-cache-proto` |

---

## 3. Local vs. Remote CI Verification Boundary

- **Verified in `3a78af8a7d`:** `10/10` `varta-cache-proto` tests pass.
- **Not Verified Locally:** Real `redis-cli`, `go-redis`, `ioredis`, and `redis-py` E2E tests are **`NOT_RUN`** (`redis-cli`, `go`, `node` = `NOT_INSTALLED`).
