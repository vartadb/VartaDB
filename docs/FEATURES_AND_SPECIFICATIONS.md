# VartaDB — Feature List, Capability List & Technical Specifications

**Versi Saat Ini:** Phase 2.5 (`S01–S07, S09–S11` Verified Locally; `S08` & `S12` Pending)  
**Bahasa Implementasi:** Rust (`rustc 1.100.1`, `#![forbid(unsafe_code)]` di seluruh 14 package workspace)

---

## 1. Feature List (Daftar Fitur)

### A. Core Engine & Storage
- **Dual Durability Profile:**
  - `DurabilityMode::Memory`: Penyimpanan in-memory berkecepatan tinggi dengan MVCC penuh.
  - `DurabilityMode::Disk`: Persistensi WAL (`VDBW`), Checkpoint (`VDBC`), Manifest (`VDBM`), dan Segmen Disk Imutabel `VDBS` v2.
- **Segmen Disk `VDBS` v2 & Hybrid Cache (`M8`):**
  - Blok data terenkripsi/CRC32 (target 16 KiB plaintext), Bloom filter per segmen, sparse index binary-search, serta footer & trailer fail-closed.
  - `HybridBlockCache`: LRU cache terikat anggaran RAM (`max_cache_bytes`); eviction hanya membuang blok bersih dari RAM.
  - Compaction k-way streaming (`O(k * block_size)` RAM) dengan reklamasi versi MVCC & tombstone berdasarkan `min_active_snapshot_seq`.
- **Synchronous WAL Group Commit (`M8`):**
  - `GroupCommitter` menggabungkan commit konkuren ke dalam batch `write_all` + satu `sync_file` (`fsync`).
- **Crash Recovery & Fail-Closed Integrity:**
  - Deteksi exclusive directory lock (`File::try_lock`).
  - Pemotongan otomatis *torn trailing write* pada akhir WAL, dan penolakan fail-closed (`ErrorCode::Corruption`) untuk kerusakan interior atau salah kunci.
  - State `write_disabled` + `UNKNOWN_COMMIT` apabila `fsync` gagal di tengah commit.

### B. Transaksi, MVCC & Relasional
- **MVCC Snapshot Isolation:** Read-own-writes, deteksi konflik tulis-tulis (*first-committer-wins* -> `Conflict`), atomisitas multi-koleksi, dan GC versi terikat snapshot aktif.
- **Tipe Data Kaya:** `Null`, `Bool`, `Int` (`i64`), `FiniteF64` (menolak `NaN`/`±Infinity`), `Decimal` (presisi base-10 hingga skala 38), `Timestamp` (nanosecond Unix epoch), `String`, `Bytes`, `Array`, dan `Object`.
- **Canonical JSON Transport:** Tag eksplisit `$varta_i64`, `$varta_bytes_b64`, `$varta_decimal`, dan `$varta_ts_nanos` serta penolakan kunci duplikat.
- **Skema, Index & Relasional (`M9`):**
  - `CollectionSchema` (`strict: true`, `required`, `nullable`, tanpa koersi tipe diam-diam) + `SchemaMigration` online.
  - `FieldConstraint`: `NonEmptyString`, `IntRange`, `DecimalRange`, dan **`ForeignKey`** (validasi integritas referensial saat commit).
  - Secondary index tunggal & komposit, unik & non-unik, serta `build_index_online` tanpa memblokir reader aktif.
- **Durable Idempotency, PITR & CDC (`M11`):**
  - Rekonsiliasi `request_id` idempoten yang tersimpan di WAL (`commit_managed_idempotent`, `GET /v1/idempotency/{request_id}`).
  - Backup online terenkripsi dengan kunci terpisah + arsip WAL (`wal_archive.log`) dan Point-in-Time Recovery (`restore_pitr_to_commit_seq` untuk `EngineMetrics::latest_commit_seq`, `restore_pitr_to_wal_seq` untuk 1-based WAL frame seq; legacy `restore_pitr` / `--to-seq` alias ke `--to-wal-seq` dengan peringatan `W71-PITR-SEQ-DRIFT`). `POST /v1/admin/restore` saat ini hanya mendukung **full restore** (PITR tertarget dijalankan offline via CLI).
  - Change Data Capture stream (`GET /v1/cdc`, `Session::cdc_since`) terurut per `commit_seq` dan difilter RBAC.

### C. Query Languages (`VartaQL`, `.vql` & `SQL S1/S2`, `.sql`) over Shared Typed IR (`S03`, `S04`, `S06`, `S07`)
- **Shared Typed IR (`varta-ir`):** Representasi logis bersama dengan logika predicate tiga-nilai Kleene (`True`/`False`/`Unknown`), `UNKNOWN_FIELD`, dan `UNSUPPORTED_FEATURE`.
- **VartaQL v0.2-draft:** Pipeline terurut (`Vec<PipelineStage>`), `.take()`, `.group()`, `.aggregate()`, alias mundur `.limit`/`.group_by`/`.agg`, backtick identifier, multi-key `sort`, `.join`, `.union`, dan `EncryptedSpillSorter`.
- **SQL S1/S2 (`varta-sql`):** `CREATE TABLE` (`_id TEXT PRIMARY KEY`), `CREATE INDEX`, `INSERT`, `UPDATE`, `DELETE`, `SELECT`, `INNER JOIN`, `GROUP BY`/`COUNT`/`SUM`, `$1` positional binding, dan `--language sql`.
- **Typed Query Contracts (`S06`):** Kontrak kueri versi imutabel (`(name, version)`), validasi input/output (membedakan optional vs nullable), inferensi efek `IrEffect`, interseksi kebijakan (`server ∩ tenant ∩ principal ∩ contract`, `L18`), invalidasi rencana saat perubahan katalog, dan sidik jari audit SHA-256 (`L21`).
- **Guarded Mutations (`S07`):** Intent `change`, `preview` read-only teredaksi dengan batas `max_affected`, approval terpisah (*separation of duties*), eksekusi one-use atomik dengan pengecekan epoch mutasi koleksi (`L19`), dan penolakan bypass VartaQL/SQL langsung (`L20`).

### D. Keamanan Enterprise (`M5`, `M12`)
- **Transport:** `rustls` TLS 1.3 default (dengan fallback TLS 1.2 AEAD-only untuk klien LibreSSL seperti Python bawaan macOS), penolakan bind plaintext non-loopback (`SEC-01`), dan dukungan mTLS (`WebPkiClientVerifier`).
- **Autentikasi & Otorisasi:** Argon2id one-time owner bootstrap, login throttling, bearer token CSPRNG 256-bit dengan TTL & revokasi, OIDC JWT HS256 (`OidcVerifier`), `MtlsIdentityMap`, dan deny-by-default collection RBAC.
- **Kriptografi & Multi-Tenancy:**
  - `XChaCha20-Poly1305` AEAD dengan nonce CSPRNG 192-bit & AAD binding, `ZeroizeOnDrop` key wrapper, cek izin file `0o600` & anti-symlink.
  - `KeyHierarchy` (KEK/DEK envelope encryption & `rotate_kek` online tanpa re-enkripsi segmen).
  - `TenantManager` (isolasi lintas-tenant & kuota per-tenant `max_collections`, `max_storage_bytes`, `max_concurrent_queries`).
  - `RowFieldPolicy` (filter kepemilikan baris & dynamic masking `Redact`, `PartialEmail`, `Nullify`) + `ChainedAuditLog` (SHA-256 hash chain + `verify_chain()`).

### E. Server, CLI, SDK & Observability
- **HTTP/TLS Server (`/v1`):** `/v1/health`, `/v1/ready`, `/v1/metrics` (Prometheus text exposition), `/v1/auth/login`, `/v1/auth/logout`, `/v1/query`, `/v1/transactions/**`, `/v1/idempotency/{request_id}`, `/v1/cdc`, `/v1/admin/users`, `/v1/admin/checkpoint`, `/v1/admin/restore` (full restore only; PITR tertarget via `vartadb restore --to-commit-seq` / `--to-wal-seq`).
- **CLI (`vartadb`):** `init`, `serve`, `query` (`--vql` / `--file`), `shell` (REPL interaktif), `backup`, `restore` (`--to-commit-seq` / `--to-wal-seq` / legacy `--to-seq` dengan peringatan `W71-PITR-SEQ-DRIFT`), `inspect`.
- **SDKs:** Async Rust SDK (`varta-client`), Python SDK (`sdks/python`), TypeScript/JS SDK (`sdks/typescript`), serta Embedded Rust API (`varta-core`).

---

## 2. Capability List (Kemampuan & Batasan)

| Area | Didukung Penuh (P1–P2) | Belum Didukung / Ditunda (P3–P4) |
|---|---|---|
| **Deployment** | Single-node, single-process (embedded atau server `/v1`) | Distributed clustering, replikasi multi-node, sharding |
| **Query Language** | VartaQL v0.2-draft & SQL S1/S2 over shared `varta-ir` (`join`, `union`, `group`, `aggregate`, contracts, guarded mutations) | `LEFT/OUTER JOIN`, `HAVING`, subquery/CTE SQL, full-text, vector/graph search |
| **Relasional** | Skema ketat, unique/composite index, FK check saat insert/update, inner join | `ON DELETE CASCADE` / `RESTRICT` otomatis, deklarasi FK via sintaks DDL VQL |
| **Isolasi Transaksi** | MVCC Snapshot Isolation (*first-committer-wins*) | Serializable (SSI) anti *write skew* |
| **Platform** | Rust 1.100.1 (`aarch64-apple-darwin` teruji lokal; Linux/Windows via CI matrix; **Windows NTFS power-loss directory-metadata durability = `NOT_CERTIFIED` (`W71-WIN-01` / `W71-WIN-04`)**) | FreeBSD, mobile/embedded non-desktop targets |

---

## 3. Technical Specifications (Spesifikasi Teknis Default)

### A. Structural & Input Limits (`varta-types::Limits`)
| Parameter | Nilai Default | Keterangan |
|---|---|---|
| `max_nesting_depth` | `32` | Kedalaman maksimum nested object/array |
| `max_document_bytes` | `1 MiB` (`1,048,576` B) | Ukuran maksimum estimasi satu dokumen |
| `max_object_fields` | `1,024` | Jumlah field maksimum dalam satu object |
| `max_array_elements` | `10,000` | Jumlah elemen maksimum dalam satu array |
| `max_id_bytes` | `256` B | Panjang maksimum `_id` (UTF-8 string) |
| `max_identifier_bytes` | `128` B | Panjang maksimum nama koleksi / field |

### B. VQL & Execution Limits (`VqlLimits`, `ExecutionLimits`)
| Parameter | Nilai Default | Keterangan |
|---|---|---|
| `max_query_bytes` | `64 KiB` | Panjang maksimum string VQL |
| `max_tokens` | `4,096` | Jumlah token maksimum hasil lexer |
| `max_expr_depth` | `64` | Kedalaman maksimum ekspresi boolean / nested union |
| `max_sort_memory_bytes` | `16 MiB` | Batas RAM sort sebelum error atau spill terenkripsi (`spill_dir`) |
| `max_affected_rows` | `10,000` | Batas baris per operasi `update` / `delete` |
| `stream_chunk_size` | `256` | Ukuran chunk streaming hasil query |
| `max_result_rows` | `100,000` | Batas baris maksimum yang dikembalikan satu query |

### C. Transaction, Storage & Network Defaults (`TxnConfig`, `DiskConfig`, `ServerConfig`)
| Parameter | Nilai Default | Keterangan |
|---|---|---|
| `max_active_snapshots` | `256` | Batas snapshot MVCC aktif bersamaan |
| `max_writes_per_txn` | `10,000` | Batas write-set per transaksi |
| `txn_timeout` | `30s` | Batas umur transaksi aktif |
| `max_frame_bytes` | `16 MiB` | Ukuran maksimum payload frame WAL/Checkpoint/Segment |
| `DEFAULT_BLOCK_TARGET_BYTES` | `16 KiB` | Target ukuran plaintext blok data `VDBS` v2 |
| `HybridCacheConfig.max_cache_bytes` | `64 MiB` | Anggaran RAM untuk `HybridBlockCache` |
| `GroupCommitConfig` | `2,000 us` / `64` commits | Batas tunggu & ukuran batch `fsync` group commit |
| `ServerConfig.bind_addr` | `127.0.0.1:7443` | Alamat bind default server |
| `ServerConfig.max_body_bytes` | `2 MiB` | Batas ukuran HTTP request body `/v1` |

### D. Measured Performance Baseline (`aarch64-apple-darwin`, Release Build)
- **P1 Memory PK Read (32 clients, 2,000 docs):** `144,856 ops/s` | `p50 = 144 us` | `p99 = 1,144 us`
- **P1 Disk Warm PK Read (32 clients, 2,000 docs):** `77,340 ops/s` | `p50 = 238 us` | `p99 = 2,213 us`
- **P2 `VDBS` v2 7.9× Cache RAM Point Lookup (4,030 KiB segmen vs 512 KiB cache):** `4,388 ops/s` | `p50 = 213 us` | `p99 = 507 us` | `1,970` evictions, zero OOM
- **P2 Group Commit (8 concurrent writers, 200 commits):** `1,030 ops/s` | `p50 = 6.99 ms` | `p99 = 23.06 ms` (`25` `fsync` calls)
