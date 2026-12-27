# Wave 1 Isolated Prototypes Report (Tracks E, F, G, H, I)

**Branch:** `p3/wave1-prototypes`
**Isolation Guarantee:** Zero modifications to any existing production crate (`varta-core`, `varta-query`, `varta-sql`, `varta-storage`, `varta-ir`, `varta-txn`, etc.). All 5 prototypes are isolated workspace crates enforcing `#![forbid(unsafe_code)]`.

## Summary & Recommendations

| Track | Crate | Tests Passed | Recommendation | Rationale |
| --- | --- | --- | --- | --- |
| **Track E** | `crates/varta-opt-proto` | 6 / 6 | **GO** | Cost model, NDV/range selectivity, predicate pushdown, greedy join ordering, `IndexScan` vs `SeqScan`, `HashJoin` vs `NestedLoopJoin`, epoch-based plan cache invalidation, `EXPLAIN ANALYZE`, bounded search/expr depth, and semantic equivalence against brute-force reference evaluator all verified. Ready for `varta-query` integration design (ADR). |
| **Track F** | `crates/varta-pgwire-proto` | 4 / 4 | **GO** | PG v3 startup, `SSLRequest` framing, `CancelRequest` registry, simple query, extended query (`Parse`/`Bind`/`Describe`/`Execute`/`Sync`), `RowDescription`/`DataRow`, Type OIDs, SQLSTATEs, `ReadyForQuery` tx status (`I`/`T`/`E`), and bounded packet limits verified over loopback TCP. Ready for `varta-server` integration design + full TLS (`rustls`) wiring. |
| **Track G** | `crates/varta-mysqlwire-proto` | 4 / 4 | **CONDITIONAL_GO** | Handshake v10, `HandshakeResponse41`, `COM_PING`/`COM_QUERY`/`COM_QUIT`, `ColumnDefinition41`, MySQL type mapping, and dialect boundary rejections (`ENGINE=`, `AUTO_INCREMENT`, `LOCK TABLES`) verified over loopback TCP. Conditional on full `mysql_native_password`/`caching_sha2_password` auth & prepared-statement (`COM_STMT_PREPARE`) scope decision before productionizing. |
| **Track H** | `crates/varta-cache-proto` | 4 / 4 | **GO** | RESP2 parser/serializer, `GET`/`SET`/`DEL`/`EXISTS`/`EXPIRE`/`TTL`/`INCR`/`DECR`/`DBSIZE`/`FLUSHDB`, bounded memory + LRU eviction, optional atomic JSON snapshot persistence, concurrency safety, and strict non-authoritative `CacheOrigin::EphemeralCache` isolation verified. |
| **Track I** | `crates/varta-migrate` | 4 / 4 | **GO** | Strictly read-only `SourceCatalogReader` trait, PostgreSQL-first schema discovery & type mapping, compatibility assessment (`Compatible`/`CompatibleWithWarnings`/`Incompatible`), dry-run DDL generation, resumable checkpointed batch import, deterministic logical checksums, row-count & `NOT NULL`/`PRIMARY KEY` reconciliation verified. |

**Total:** 22 / 22 unit & loopback integration tests passing.

## Verification Commands & Results

- `cargo fmt --all -- --check`: PASS
- `CARGO_TARGET_DIR=/Users/daniel/DEV/target-m16a-raftrs cargo clippy -p varta-opt-proto -p varta-pgwire-proto -p varta-mysqlwire-proto -p varta-cache-proto -p varta-migrate --all-targets -- -D warnings`: PASS (0 warnings)
- `CARGO_TARGET_DIR=/Users/daniel/DEV/target-m16a-raftrs cargo test -p varta-opt-proto -p varta-pgwire-proto -p varta-mysqlwire-proto -p varta-cache-proto -p varta-migrate`: PASS (22 passed, 0 failed)
- `python3 scripts/validate_governance.py --ci`: PASS
