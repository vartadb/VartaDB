# Track H: VartaCache RESP2 Command Compatibility Matrix (`varta-cache-proto`)

**Crate:** `crates/varta-cache-proto` (`#![forbid(unsafe_code)]`)
**External CLI Status (`redis-cli`):** `NOT_RUN (tool not installed locally)` — all RESP2, TTL, LRU eviction, concurrency, and snapshot recovery checks are verified via real Rust loopback TCP & unit tests.
**Isolation Guarantee:** `CacheIsolationPolicy { authoritative: false, origin: CacheOrigin::EphemeralCache }` — strictly non-authoritative ephemeral cache; never bypasses VartaDB WAL/MVCC/SSI.

---

## 1. RESP2 Command Compatibility Matrix

| Command | Status | Semantics & Verification |
| --- | --- | --- |
| `PING` | `SUPPORTED` | Returns `+PONG\r\n`. |
| `GET key` | `SUPPORTED` | Lazy TTL expiry check; returns bulk string or `$-1\r\n` (nil); updates LRU order. |
| `SET key value [EX sec \| PX ms]` | `SUPPORTED` | Bounded memory check + LRU eviction; rejects single entries exceeding `max_bytes` (`EntryTooLarge`). |
| `DEL key` | `SUPPORTED` | Removes key, frees tracked bytes, returns `:1` or `:0`. |
| `EXISTS key` | `SUPPORTED` | Respects TTL expiry; returns `:1` or `:0`. |
| `EXPIRE key seconds` | `SUPPORTED` | Sets/updates TTL on existing live key; returns `:1` or `:0`. |
| `TTL key` | `SUPPORTED` | Returns remaining seconds, `-1` (no expiry), or `-2` (missing/expired). |
| `INCR key` / `DECR key` | `SUPPORTED` | Atomic 64-bit integer increment/decrement; rejects non-integer values with `-ERR`. |
| `DBSIZE` | `SUPPORTED` | Purges expired entries and returns live key count. |
| `FLUSHDB` | `SUPPORTED` | Clears all entries and resets `used_bytes` to `0`. |
| `MGET` / `MSET` / `HGET` / `LPUSH` / `ZADD` / `PUBSUB` | `UNSUPPORTED` | Returns `-ERR unknown or unsupported command`; out of MVP scope. |
| `AUTH` / `ACL` / `TLS` | `UNSUPPORTED (proto)` | Planned for production `varta-cache` ADR. |
| **Snapshot Persistence** | `SUPPORTED` | `save_snapshot` / `load_snapshot` (atomic temp-file + rename JSON snapshot; skips expired keys on load; verified across TCP restart). |
| **External `redis-cli` Test** | `NOT_RUN` | `redis-cli` not installed on host; verified via 8-task concurrent TCP + malformed RESP2 + 250-key TTL load + LRU pressure tests. |

---

## 2. Track H Recommendation

- **Recommendation:** **GO** — Ready for `varta-cache` production ADR (adding `AUTH`/`TLS`, `MGET`/`MSET`, and optional read-through invalidation hooks).
