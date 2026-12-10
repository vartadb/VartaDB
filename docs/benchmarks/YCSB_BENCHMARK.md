# VartaDB YCSB Benchmark Suite (Core Workloads A–F)

Harness benchmark bergaya **[YCSB (Yahoo! Cloud Serving Benchmark)](https://github.com/brianfrankcooper/YCSB)** untuk VartaDB diimplementasikan di [ycsb_bench.rs](../../crates/varta-core/examples/ycsb_bench.rs). Setiap workload diuji secara penuh dengan fase **`LOAD`** (memuat dataset awal ke tabel `usertable`, kunci `_id = user{k:010}`, `key_num`, `field0..field9` masing-masing `100` byte) lalu fase **`RUN`** pada engine terisolasi.

## 1. Spesifikasi Workload & Generator Distribusi

- **Generator PRNG:** Deterministik 64-bit `SplitMix64` (per-worker seed dari `--seed ^ worker_id`).
- **Distribusi Kunci (`theta = 0.99`):**
  - **Scrambled Zipfian (`ZipfianParams` + 64-bit FNV-1a):** Memetakan kunci populer secara merata ke seluruh keyspace untuk Workloads **A, B, C, E, F**.
  - **Skewed Latest:** Memfokuskan pembacaan pada record yang paling baru disisipkan (`max_key - zipfian(max_key)`) untuk Workload **D**.
- **6 Core YCSB Workloads:**
  - **Workload A (Update heavy):** `50% READ / 50% UPDATE` (Zipfian).
  - **Workload B (Read mostly):** `95% READ / 5% UPDATE` (Zipfian).
  - **Workload C (Read only):** `100% READ` (Zipfian).
  - **Workload D (Read latest):** `95% READ / 5% INSERT` (Latest).
  - **Workload E (Short ranges):** `95% SCAN (1..100)` terindeks (`key_num >= $start`, urut `key_num ASC`, batas `.take(len)` / `LIMIT`) + `5% INSERT` (Zipfian).
  - **Workload F (Read-modify-write):** `50% READ / 50% atomic READ-MODIFY-WRITE` (`begin → read → update → commit` MVCC Snapshot Isolation dengan batas retry konflik `MAX_RMW_RETRIES = 8`).

## 2. Lingkungan Uji & Konfigurasi Reproduksi (`2026-12-10`)

- **Mesin & OS:** `macOS` (`aarch64` / `Apple M1`, `8` CPU cores, `8 GiB` RAM), disk internal APFS.
- **Toolchain & Mode:** `rustc 1.100.1 (20ddd0171 2026-11-25)`, profile `--release`.
- **Parameter Standar (Run 1 & Run 2):** `recordcount = 10,000`, `operationcount = 10,000`, `threads = 8`, `seed = 42`, `fieldcount = 10`, `fieldlength = 100`.
- **Log Mentah Terbaru (After Optimization):** [ycsb_raw_results.log](ycsb_raw_results.log)

### Perintah Reproduksi

```sh
# Run 1: YCSB A-F — Disk Profile (XChaCha20-Poly1305 AEAD + GroupCommit fsync), VartaQL
cargo run --release -p varta-core --example ycsb_bench -- \
  --workload ALL --profile disk --language vartaql \
  --recordcount 10000 --operationcount 10000 --threads 8 --seed 42

# Run 2: YCSB A-F — Memory Profile (ephemeral RAM), VartaQL
cargo run --release -p varta-core --example ycsb_bench -- \
  --workload ALL --profile memory --language vartaql \
  --recordcount 10000 --operationcount 10000 --threads 8 --seed 42

# Run 3: Paritas SQL S1/S2 — Workload A Disk Profile (2k records / 2k ops)
cargo run --release -p varta-core --example ycsb_bench -- \
  --workload A --profile disk --language sql \
  --recordcount 2000 --operationcount 2000 --threads 8 --seed 42
```

---

## 3. Optimasi Planner & MVCC Index (Before vs After)

Temuan benchmark baseline awal mendorong dua optimasi terarah tanpa mengubah semantik MVCC Snapshot Isolation maupun aturan tipe 3VL:
1. **`PrimaryKeyLookup` Pushdown pada `_id == $id`** ([planner.rs](../../crates/varta-query/src/planner.rs), [executor.rs](../../crates/varta-query/src/executor.rs)):
   Mutasi (`UPDATE` / `DELETE`) dan query dengan filter tunggal `_id == <string>` langsung memetakan ke `O(1)` `PhysicalPlan::PrimaryKeyLookup` (`tx.get`) menggantikan `O(N)` `CollectionScan`.
2. **`O(log N + K)` `IndexRangeScan` + Pushdown `Sort`/`Limit`** ([mvcc.rs](../../crates/varta-txn/src/mvcc.rs), [coordinator.rs](../../crates/varta-txn/src/coordinator.rs), [planner.rs](../../crates/varta-query/src/planner.rs)):
   Mengubah struktur indeks tunggal dari `BTreeSet<(IndexKey, RecordId)>` menjadi `BTreeMap<IndexKey, BTreeSet<RecordId>>`, memvalidasi homogenitas tipe kunci (`L06`/`L15`) via batas `O(log N)`, dan mem-pushdown `.sort(field asc[, _id asc]).take(N)` pada rentang lower-bounded langsung ke `BTreeMap::range(...).take(limit)` dengan tetap mempertahankan penggabungan `write_set` read-your-own-writes saat transaksi aktif memiliki mutasi tertunda.

---

## 4. Hasil Pengukuran Aktual (Pasca-Optimasi & Perbandingan Baseline)

### 4.1. Profile `disk` (`XChaCha20-Poly1305` + `GroupCommit fsync`) — VartaQL (`10k/10k`, `8` threads)

| Workload | Mix | Before (ops/s) | After (ops/s) | Speedup | RunTime (ms) | Read Avg / p99 (µs) | Mutate/Scan Avg / p99 (µs) | RSS (KiB) | Disk (KiB) | Conflict Retries | Errors |
|---|---|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|
| **A** | 50% R / 50% U | 98.7 | **289.2** | **2.9×** | 34,572.8 | 21,862.4 / 72,046 | UPDATE: 33,484.9 / 96,959 | 119,952 | 20,801 | 151 | 0 |
| **B** | 95% R / 5% U | 926.4 | **2,007.9** | **2.2×** | 4,980.3 | 3,436.9 / 25,114 | UPDATE: 14,158.4 / 182,106 | 83,552 | 14,586 | 2 | 0 |
| **C** | 100% R | 77,128.0 | **72,772.5** | ~1.0× | 137.4 | 107.6 / 558 | — | 86,752 | 13,884 | 0 | 0 |
| **D** | 95% R / 5% I | 2,661.3 | **2,699.9** | ~1.0× | 3,703.8 | 2,597.9 / 17,523 | INSERT: 9,437.9 / 24,691 | 81,760 | 14,614 | 0 | 0 |
| **E** | 95% Scan / 5% I | 96.8 | **1,995.7** | **20.6×** | 5,010.8 | — | SCAN: 3,655.5 / 17,332 | 108,320 | 14,608 | 0 | 0 |
| **F** | 50% R / 50% RMW | 97.6 | **295.7** | **3.0×** | 33,817.7 | 16,069.1 / 48,056 | RMW: 38,067.0 / 106,143 | 95,664 | 20,812 | 355 | 0 |

### 4.2. Profile `memory` (RAM) — VartaQL (`10k/10k`, `8` threads)

| Workload | Mix | Before (ops/s) | After (ops/s) | Speedup | RunTime (ms) | Read Avg / p99 (µs) | Mutate/Scan Avg / p99 (µs) | RSS (KiB) | Conflict Retries | Errors |
|---|---|---:|---:|---:|---:|---:|---|---:|---:|---:|
| **A** | 50% R / 50% U | 147.7 | **60,674.6** | **410.8×** | 164.8 | 113.0 / 388 | UPDATE: 148.2 / 528 | 160,048 | 152 | 0 |
| **B** | 95% R / 5% U | 1,511.0 | **85,569.3** | **56.6×** | 116.9 | 90.1 / 316 | UPDATE: 112.7 / 339 | 151,136 | 0 | 0 |
| **C** | 100% R | 122,442.0 | **110,272.2** | ~0.9× | 90.7 | 70.5 / 231 | — | 150,240 | 0 | 0 |
| **D** | 95% R / 5% I | 119,493.2 | **112,554.9** | ~0.9× | 88.8 | 68.2 / 219 | INSERT: 77.5 / 235 | 150,384 | 0 | 0 |
| **E** | 95% Scan / 5% I | 89.3 | **8,434.7** | **94.5×** | 1,185.6 | — | SCAN: 908.2 / 6,248 | 112,192 | 0 | 0 |
| **F** | 50% R / 50% RMW | 143.8 | **49,806.9** | **346.4×** | 200.8 | 110.4 / 368 | RMW: 208.2 / 657 | 157,056 | 287 | 0 |

### 4.3. Paritas SQL S1/S2 (`disk` — Workload A, `2k/2k`, `8` threads)

| Bahasa | Mix | Before (ops/s) | After (ops/s) | Speedup | RunTime (ms) | Read Avg / p99 (µs) | Update Avg / p99 (µs) | RSS (KiB) | Disk (KiB) | Conflict Retries | Errors |
|---|---|---|---|---:|---:|---:|---|---:|---:|---:|---:|
| **SQL S1/S2** | 50% R / 50% U | 175.6 | **293.6** | **1.7×** | 6,811.4 | 21,074.7 / 65,110 | 33,117.7 / 93,027 | 29,136 | 4,179 | 43 | 0 |

---

## 5. Kesimpulan Pengukuran

- **Zero Errors:** Seluruh Workloads **A–F** pada `disk`, `memory`, dan paritas **SQL** selesai dengan **`Errors = 0`** dan MVCC Snapshot Isolation terjaga penuh.
- **CPU & Latensi Mutasi:** Pada `memory`, Workload A melonjak dari `147.7` ke **`60,674.6 ops/s`** (**410.8×**), Workload F dari `143.8` ke **`49,806.9 ops/s`** (**346.4×**), dan Workload E dari `89.3` ke **`8,434.7 ops/s`** (**94.5×**).
- **Batas Fisik `fsync` pada `disk`:** Workload A & F pada `disk` kini murni dibatasi oleh latensi `fsync` fisik APFS per batch commit (`~289–296 ops/s`, pemakaian CPU turun >10× dari `1:55` ke `10.27s` pada Workload A), sedangkan Workload E naik **20.6×** (`96.8 → 1,995.7 ops/s`).
