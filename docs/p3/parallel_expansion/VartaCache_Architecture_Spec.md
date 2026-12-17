# VartaCache Architecture Specification (`RESP2` / `RESP3`)

**Track:** `H` (`p3/parallel-vartacache`) | **Status:** `DESIGN_SPEC` (`NO VartaCache code implemented`)  
**Prerequisites:** Owner PRD Expansion Approval + `ADR-0022` (Strict DB-Cache Separation)

---

## 1. Purpose & Strict Separation Invariant
`VartaCache` is an **ephemeral, bounded-memory, Redis-compatible (`RESP2` / `RESP3`) caching and pub/sub service** (`crates/varta-cache`, `#![forbid(unsafe_code)]`).

> **NON-NEGOTIABLE INVARIANT:** `VartaCache` **NEVER** shares mutable storage, WAL, MVCC/SSI state, or authoritative transaction logs with `varta-storage`, `varta-txn`, or `varta-core`. Authoritative DB records and financial (`FMC`) state reside exclusively in VartaDB's transactional engine.

## 2. Protocol & Command Scope
- **Wire Protocol:** `RESP2` and `RESP3` (`HELLO 2|3`, `PING`, `ECHO`, `QUIT`, `AUTH [username] password` integrated with `varta-security` token/RBAC).
- **Core Key-Value & TTL:** `GET`, `SET [EX|PX|EXAT|PXAT|NX|XX]`, `MGET`, `MSET`, `DEL`, `UNLINK`, `EXISTS`, `EXPIRE`, `PEXPIRE`, `TTL`, `PTTL`, `PERSIST`.
- **Atomic Operations:** `INCR`, `DECR`, `INCRBY`, `DECRBY`, `SETNX`, `GETSET` / `GETDEL` using per-shard atomic lock-free/fine-grained synchronization (no blocking Tokio reactor threads).
- **Data Structures (Phase 2):** Bounded `HASH` (`HGET`/`HSET`/`HDEL`), `LIST` (`LPUSH`/`RPOP`/`LLEN`), `SET` (`SADD`/`SREM`/`SISMEMBER`), `ZSET` (`ZADD`/`ZRANGE`).
- **Pub/Sub:** `SUBSCRIBE`, `UNSUBSCRIBE`, `PUBLISH`, `PSUBSCRIBE` with bounded per-subscriber slow-consumer queues (drop/disconnect policy on overflow to protect server RSS).

## 3. Bounded Memory, Eviction & Optional Persistence
- **Memory Budget:** Mandatory `max_memory_bytes` configuration; tracks per-entry overhead + key/value heap bytes.
- **Eviction Policies:** `allkeys-lru` (default, approximated sampled LRU), `volatile-lru`, `allkeys-lfu`, `volatile-ttl`, and `noeviction` (returns `-OOM command not allowed when used memory > 'maxmemory'`).
- **Active + Passive Expiration:** Lazy check on read + bounded probabilistic background sweep (capped CPU/op budget per tick).
- **Optional Persistence (Non-Authoritative):** Disabled by default (`ephemeral`). Optional snapshot (`RDB`-like periodic dump) or bounded `AOF` strictly for warm-cache restart — explicitly documented as **cache-only (lossy on crash)**, never ACID.

## 4. Security & Multi-Tenancy
- TLS via `tokio-rustls`; `AUTH` maps to `varta-security` user/ACL with key-prefix namespace isolation (`tenant:<id>:`).
- Dangerous admin commands (`FLUSHALL`, `CONFIG`, `KEYS *` unbounded) disabled or restricted to admin role with bounded `SCAN`.
