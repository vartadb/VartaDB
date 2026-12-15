# Panduan Lengkap VartaDB — Administrator & User

Dokumen ini berisi panduan praktis **VartaDB** (berdasarkan rilis developer alpha **v0.2.0-alpha.1** serta kapabilitas terintegrasi **Phase 3 M15 SSI & M14 Temporal Branches** di workspace `0.2.0-dev`) yang dibagi menjadi dua bagian:
- **Bagian A — Administrator:** Install & build, inisialisasi kunci enkripsi `XChaCha20-Poly1305`, menjalankan server TLS 1.3, monitoring `/v1/metrics` & `/v1/capabilities`, manajemen user/RBAC/multi-tenancy/OIDC, **Durable Chained Audit Log** & **Bounded Durable CDC**, kuota branch & temporal (`TxnConfig`), checkpoint, backup & PITR restore, serta troubleshooting.
- **Bagian B — User & Developer:** Penggunaan **Unified CLI** (`vartadb query`, `vartadb shell`, `vartadb profile`, meta-command `\...`, format `table|json|csv`), sintaks **VartaQL v0.4** & **SQL S1/S2** (`INFORMATION_SCHEMA`, CTE, subquery, `DECIMAL`/`TIMESTAMP`), transaksi **Snapshot Isolation & Serializable (SSI / SQLSTATE 40001)**, **Temporal Snapshots (`AS OF SYSTEM TIME` / `.as_of()`) & Copy-on-Write Branches (`CREATE/DROP/SHOW BRANCHES`)**, serta SDK (Rust, Python, TypeScript/JS, dan Embedded Engine).

> **Catatan:** Untuk panduan lengkap seluruh SDK & konektor (Rust, Python, TypeScript/JS, Go, Java, PHP, JDBC/ODBC, dan integrasi BI), lihat repositori resmi [VartaDB-Connector](https://github.com/vartadb/VartaDB-Connector) ([Panduan EN](https://github.com/vartadb/VartaDB-Connector/blob/main/docs/CONNECTORS_DEVELOPER_GUIDE.md) | [Panduan ID](https://github.com/vartadb/VartaDB-Connector/blob/main/docs/CONNECTORS_DEVELOPER_GUIDE.id.md)). Untuk prosedur respons insiden mendalam, lihat [runbook.md](runbook.md) dan daftar batasan di [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md). Status rilis & kualifikasi dicatat di [STATUS.md](STATUS.md).

---

# Bagian A: Panduan Administrator

## A.1. Install & Build

Pastikan toolchain Rust (`1.100.1`, sesuai `rust-toolchain.toml`) sudah terpasang, lalu build binary release atau install `vartadb` ke PATH:

```sh
# Build workspace dalam mode release
cargo build --workspace --release
./target/release/vartadb --help

# (Opsional) Install binary `vartadb` ke ~/.cargo/bin
cargo install --path crates/varta-cli
vartadb --help
```

Subcommand utama `vartadb`:
- `init` — Inisialisasi direktori data & kunci enkripsi baru (`0o600`)
- `serve` — Menjalankan server HTTP/TLS `/v1`
- `query` — Menjalankan satu query VartaQL/SQL (`--language vartaql|sql`) atau skrip batch (`--file`), mendukung `--format table|json|csv` dan `--timeout`
- `shell` — REPL interaktif terpadu VartaQL & SQL (`--language vartaql|sql`, meta-command `\...`, autocomplete skema, multiline, redaksi rahasia di history)
- `profile` — Mengelola profil koneksi CLI yang aman (tanpa menyimpan password plaintext)
- `backup` — Membuat backup terenkripsi + arsip WAL (termasuk state branch)
- `restore` — Memulihkan backup (mendukung PITR `--to-seq`)
- `inspect` — Inspeksi read-only manifest, checkpoint, dan WAL

---

## A.2. Inisialisasi Direktori Data & Kunci Enkripsi

`vartadb init` membuat direktori data, menghasilkan kunci master `XChaCha20-Poly1305` 256-bit dengan izin `0o600` (hanya pemilik yang boleh baca/tulis, symlink ditolak), dan menulis manifest awal:

```sh
mkdir -p /var/lib/vartadb-demo
./target/release/vartadb init \
  --data-dir /var/lib/vartadb-demo/data \
  --key-file /var/lib/vartadb-demo/master.key
```

Buat file password terproteksi untuk bootstrap akun owner pertama kali (**password tidak pernah dikirim lewat argumen CLI**):

```sh
printf 'Ganti-Password-Kuat-Anda!\n' > /var/lib/vartadb-demo/owner.pw
chmod 600 /var/lib/vartadb-demo/owner.pw
```

---

## A.3. Menjalankan Server (TLS 1.3 Default)

Secara default, VartaDB **mewajibkan TLS 1.3** dan menolak bind plaintext pada alamat non-loopback (`SEC-01`).

1. Buat sertifikat TLS (untuk pengembangan lokal bisa menggunakan `openssl`; di produksi gunakan sertifikat dari CA resmi):
   ```sh
   openssl req -x509 -newkey rsa:2048 -nodes \
     -keyout /var/lib/vartadb-demo/tls.key \
     -out /var/lib/vartadb-demo/tls.crt \
     -days 30 -subj "/CN=localhost" \
     -addext "subjectAltName=DNS:localhost,IP:127.0.0.1"
   ```

2. Jalankan `vartadb serve`:
   ```sh
   ./target/release/vartadb serve \
     --data-dir /var/lib/vartadb-demo/data \
     --key-file /var/lib/vartadb-demo/master.key \
     --bind 127.0.0.1:7443 \
     --tls-cert /var/lib/vartadb-demo/tls.crt \
     --tls-key /var/lib/vartadb-demo/tls.key \
     --owner-user admin \
     --owner-password-file /var/lib/vartadb-demo/owner.pw
   ```

*(Hanya untuk pengujian lokal tanpa TLS di loopback, tersedia flag `--allow-insecure-loopback-plaintext`.)*

---

## A.4. Operasional Harian & Manajemen Governance

### 1. Health, Readiness, Capabilities & Prometheus Metrics
```sh
# Liveness & readiness probe
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/health
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/ready

# Negosiasi kemampuan & versi bahasa (VartaQL, SQL S1/S2, SSI, dll.)
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/capabilities

# Metrik Prometheus (active_snapshots, latest_commit_seq, ssi stats, write_disabled, ready)
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/metrics
```

### 2. Membuat User & Mengatur RBAC
VartaDB menggunakan **deny-by-default RBAC** per koleksi (`read`, `write`, `ddl`, `backup`, `admin`). Login sebagai `admin` untuk mendapatkan bearer token, lalu buat user baru melalui `POST /v1/admin/users`:

```sh
TOKEN=$(curl -s --cacert /var/lib/vartadb-demo/tls.crt \
  -X POST https://127.0.0.1:7443/v1/auth/login \
  -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"Ganti-Password-Kuat-Anda!"}' \
  | python3 -c 'import sys,json; print(json.load(sys.stdin)["token"])')

curl --cacert /var/lib/vartadb-demo/tls.crt \
  -X POST https://127.0.0.1:7443/v1/admin/users \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{
    "username": "app_reader",
    "password": "Reader-Password-Kuat!",
    "grants": {
      "users": ["read"],
      "orders": ["read", "write"]
    }
  }'
```

### 3. Checkpoint Manual & Inspeksi Direktori
Checkpoint menyimpan snapshot konsisten koleksi **beserta seluruh Copy-on-Write branches (`CheckpointBranch`)** dan memangkas WAL hingga `checkpoint_seq`:
```sh
# Trigger checkpoint via HTTP API (memerlukan izin backup/admin)
curl --cacert /var/lib/vartadb-demo/tls.crt \
  -X POST https://127.0.0.1:7443/v1/admin/checkpoint \
  -H "Authorization: Bearer $TOKEN"

# Inspeksi read-only status manifest/checkpoint/WAL
./target/release/vartadb inspect \
  --data-dir /var/lib/vartadb-demo/data \
  --key-file /var/lib/vartadb-demo/master.key
```

### 4. Backup Terenkripsi, Restore & PITR (`--to-seq`)
Selalu gunakan **kunci backup terpisah** dari `master.key`:

```sh
head -c 32 /dev/urandom > /var/lib/vartadb-demo/backup.key
chmod 600 /var/lib/vartadb-demo/backup.key

# Membuat backup konsisten (menyertakan arsip WAL & metadata branch)
./target/release/vartadb backup \
  --data-dir /var/lib/vartadb-demo/data \
  --key-file /var/lib/vartadb-demo/master.key \
  --dest-dir /var/lib/vartadb-demo/backup-01 \
  --backup-key-file /var/lib/vartadb-demo/backup.key

# Restore penuh ke direktori baru (restore menolak menimpa DB aktif)
head -c 32 /dev/urandom > /var/lib/vartadb-demo/restored.key
chmod 600 /var/lib/vartadb-demo/restored.key

./target/release/vartadb restore \
  --backup-dir /var/lib/vartadb-demo/backup-01 \
  --backup-key-file /var/lib/vartadb-demo/backup.key \
  --target-dir /var/lib/vartadb-demo/restored-data \
  --target-key-file /var/lib/vartadb-demo/restored.key

# Point-in-Time Recovery (PITR) hingga commit sequence tertentu (mis. seq 25)
./target/release/vartadb restore \
  --backup-dir /var/lib/vartadb-demo/backup-01 \
  --backup-key-file /var/lib/vartadb-demo/backup.key \
  --target-dir /var/lib/vartadb-demo/pitr-data \
  --target-key-file /var/lib/vartadb-demo/restored.key \
  --to-seq 25
```

### 5. Keamanan Enterprise: Multi-Tenancy, OIDC, Durable Audit & Bounded CDC
- **OIDC Login (`POST /v1/auth/oidc`):** Server mendukung autentikasi token JWT HS256 (`OidcVerifier` / `Engine::configure_oidc`), lengkap dengan pemetaan klaim ke tenant dan role RBAC.
- **Isolasi Tenant & Kuota (`TenantManager`):** Setiap user dan koleksi dipetakan ke `tenant_id`. Akses lintas-tenant otomatis ditolak (`Forbidden`) kecuali global admin, dan jumlah kueri konkuren per tenant dibatasi oleh `TenantQuota`.
- **Dynamic Field Masking (`RowFieldPolicy`):** Field sensitif dapat disamarkan (`Redact`, `PartialEmail`, `Nullify`) baik pada query aktif maupun **query historis `AS OF SYSTEM TIME` / `.as_of()`**, serta pada predikat `WHERE`/`SORT`.
- **Durable Chained Audit Log (`ChainedAuditLog`):** Buffer memori dibatasi jumlah entri dan byte (`max_in_memory_entries`, `max_in_memory_bytes`), dengan persistensi segmen terenkripsi (`AuditDurabilityMode::DurableSegments`) dan rantai hash SHA-256 yang dapat diverifikasi via `Engine::verify_durable_audit_chain()`. Operasi `branch_create` dan `branch_drop` tercatat otomatis di log audit.
- **Bounded Durable CDC (`CdcStore`):** Hanya mempublikasikan event dari transaksi yang **sudah commit** pada branch `main` (mutasi branch eksperimental **tidak** mencemari stream CDC `main`). Mendukung consumer offset persisten, deteksi gap (`CdcGap`), dan kebijakan backpressure (`CdcBackpressurePolicy`).

### 6. Tata Kelola Memori, SSI & Kuota Temporal/Branch (`TxnConfig`)
- **MVCC Garbage Collection:** `Engine::gc_versions()` mereklamasi versi lama secara aman, tetapi **menahan** versi yang masih dibutuhkan oleh `active_snapshots`, `temporal_retention_seqs`, `temporal_pins`, maupun `base_seq` branch aktif. Setelah `drop_branch` atau `unpin_temporal`, `gc_versions()` otomatis membebaskan versi historis tersebut.
- **Kuota Branch & Pin Temporal:**
  - `max_branches` (default `16`): batas maksimum branch aktif.
  - `max_branch_bytes` (default `64 MiB`): batas total delta Copy-on-Write per branch.
  - `max_temporal_pins` (default `128`): batas pin historis aktif agar retensi tidak tumbuh tanpa batas.
  - `max_siread_entries` / `max_siread_bytes` / `max_ssi_history_txns`: batas memori pelacakan SSI (`M15`) dengan lock coarsening aman.
- **Query Contracts (`S06`) & Guarded Mutations (`S07`):** Gunakan `register_query_contract` untuk kontrak versi imutabel, dan `set_guarded_mutation_required` untuk mewajibkan alur `preview` → `approve` → `execute_guarded_mutation` pada koleksi sensitif.

---

## A.5. Troubleshoot (Masalah Umum)

| Gejala / Error | Penyebab | Tindakan Admin |
|---|---|---|
| `Forbidden: key file ... insecure permissions` atau `must not be a symlink` | Izin file kunci terlalu terbuka (mis. `0644`) atau path berupa symlink | Pastikan file kunci adalah file reguler dan jalankan `chmod 600 <key-file>`. |
| `Forbidden: plaintext binding on non-loopback address is forbidden` | Menjalankan `vartadb serve --bind 0.0.0.0:...` tanpa `--tls-cert` dan `--tls-key` | Wajib sertakan `--tls-cert` dan `--tls-key` untuk bind non-loopback. |
| `Conflict` / SQLSTATE `40001` (`SerializationFailure`) | Konflik write-skew atau read-write antidependency pada mode `IsolationLevel::Serializable` (SSI) | Ini perilaku normal SSI; pastikan aplikasi melakukan retry transaksi secara idempotent (didukung di seluruh SDK). |
| `Conflict: cannot drop branch '...' while child branches exist` / `while active transactions exist` | Masih ada branch turunan atau transaksi aktif pada branch tersebut | Tutup/commit/rollback transaksi aktif dan hapus child branch terlebih dahulu sebelum `DROP BRANCH`. |
| `ResourceLimit` pada `CREATE BRANCH`, penulisan branch, atau `pin_temporal_seq` | Melewati batas `max_branches`, `max_branch_bytes`, atau `max_temporal_pins` | Hapus branch tidak terpakai (`DROP BRANCH`), lepas pin (`unpin_temporal`), atau naikkan kuota di `TxnConfig`. |
| `Forbidden: direct mutation on '...' denied` | Koleksi dilindungi oleh kebijakan guarded mutation (`S07`, `L20`) | Jalankan mutasi lewat alur `preview` → `approve` → `execute_guarded_mutation`. |
| `StorageError` / `write_disabled` atau `UNKNOWN_COMMIT` | Disk penuh atau kegagalan `fsync` saat commit WAL | 1) Kosongkan ruang disk. 2) Hentikan server (`Ctrl-C`/`SIGTERM`). 3) Cek `vartadb inspect`. 4) Restart server (torn write di akhir WAL dipangkas otomatis). |
| `Corruption` saat startup / `inspect` | Kerusakan CRC32 atau tag AEAD pada bagian interior WAL/checkpoint, atau salah `master.key` | Pastikan `master.key` benar. Jika file rusak di interior (fail-closed), restore dari backup terverifikasi ke direktori baru. |

Detail langkah insiden lengkap tersedia di [runbook.md](runbook.md).

---

# Bagian B: Panduan User & Developer

## B.1. Unified CLI (`vartadb query`, `vartadb profile`, & `vartadb shell`)

### 1. CRUD Dasar (VartaQL v0.4)
```sh
# 1. Buat koleksi dan index
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'create collection users'

./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'create index users.age'

# 2. Insert, Read (.get / pipeline), Update, Delete
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.insert({"_id": "u1", "name": "Alice", "age": 30})'

./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --format table \
  --vql 'users.where(age >= 18).select(_id, name, age).sort(age asc).take(10)'
```

Format output mendukung `--format table`, `--format json`, dan `--format csv`. Anda juga bisa menyimpan profil koneksi tanpa menyimpan rahasia plaintext menggunakan `vartadb profile`.

### 2. Query Lanjutan VartaQL v0.4 & SQL S1/S2 (`--language sql`)
VartaQL v0.4 mendukung pipeline terurut dengan `.where`, `.join`, `.group`, `.aggregate`, `.select`, `.sort`, `.take`, `.union`, `.as_of(<seq>)`, dan `explain`:
```sh
# VartaQL v0.4: Filter -> Group -> Aggregate -> Sort -> Take
orders.where(status == "paid").group(customer_id).aggregate(total = sum(amount), cnt = count()).sort(total desc).take(10)

# Temporal snapshot read (M14) dalam VartaQL
orders.as_of(12).where(status == "paid").select(_id, amount)
```

SQL S1/S2 mendukung `CREATE TABLE` (PK komposit, `UNIQUE`, `CHECK`, `FOREIGN KEY`), `DECIMAL`, `DATE`/`TIMESTAMP`, `CASE`/`COALESCE`/`NULLIF`, `WITH` CTE, subquery (`IN`, `EXISTS`, scalar, derived `FROM`), `UNION`/`INTERSECT`/`EXCEPT`, `INFORMATION_SCHEMA` (`tables`, `columns`, `table_constraints`, `key_column_usage`, `referential_constraints`, `table_privileges`, `sql_features`), serta **Temporal & Branch SQL (M14)**:
```sh
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --language sql \
  --vql 'SELECT table_name, table_type FROM INFORMATION_SCHEMA.TABLES ORDER BY table_name;'
```

### 3. Menjalankan Skrip Batch (`.vql` / `.sql`)
```sh
./target/release/vartadb query \
  --url https://127.0.0.1:7443 \
  --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin \
  --password-file /var/lib/vartadb-demo/owner.pw \
  --language sql \
  --file ./script.sql
```

---

## B.2. Interactive Shell (`vartadb shell`)

`vartadb shell` menyediakan REPL terpadu dengan meta-command kanonik berawalan backslash (`\...`), autocomplete berbasis skema, syntax highlighting, multiline statement, timer eksekusi, dan redaksi token/password otomatis di riwayat perintah:

Meta-command utama:
- `\help` — Daftar perintah shell
- `\language vartaql|sql` — Ganti bahasa query aktif *(alias lama `.language` masih didukung sementara dengan peringatan migrasi)*
- `\version` — Tampilkan versi CLI, engine, dan bahasa
- `\databases` / `\use <db>` — Lihat daftar atau pindah database aktif
- `\tables` / `\describe <table>` / `\indexes <table>` — Eksplorasi skema, constraint, dan index
- `\format table|json|csv` — Ubah format output
- `\timing` — Toggle tampilan durasi eksekusi
- `\features` — Cek kemampuan & dukungan fitur server
- `\reset` / `\quit` — Reset buffer multiline atau keluar dari shell

Contoh sesi campuran VartaQL + SQL di dalam shell:
```text
vql> begin
vql(txn)> users.insert({"_id": "u2", "name": "Bob", "age": 25})
vql(txn)> \language sql
sql(txn)> UPDATE users SET age = 32 WHERE _id = 'u1';
sql(txn)> commit
sql> \tables
sql> \quit
```

---

## B.3. Temporal Snapshots & Copy-on-Write Branches (`M14`)

> **Catatan Cakupan:** M14 menyediakan **temporal snapshot read** dan **Copy-on-Write branching** (`CREATE BRANCH`, `DROP BRANCH`, `SHOW BRANCHES`, `diff_branch`). **Branch merging tidak termasuk** di M14 (`diff_branch` bersifat read-only untuk inspeksi perubahan dan konflik terhadap parent). Selain itu, `AS OF SYSTEM TIME <seq>` adalah sintaks temporal terpadu VartaDB (bukan klaim konformansi penuh SQL:2023 temporal).

### 1. Sintaks SQL & VartaQL (M14-D)
```sql
-- Membuat branch dari HEAD main atau dari branch parent lain
CREATE BRANCH exp_pricing;
CREATE BRANCH exp_child FROM exp_pricing;

-- Melihat daftar branch aktif
SHOW BRANCHES;

-- Membaca snapshot historis pada commit sequence tertentu (read-only)
SELECT id, val FROM orders AS OF SYSTEM TIME 15 WHERE id = 1;

-- Menghapus branch (ditolak jika masih ada child branch atau transaksi aktif)
DROP BRANCH exp_child;
DROP BRANCH exp_pricing;
```

Padanan di **VartaQL**:
```text
orders.as_of(15).where(id == 1).select(id, val)
```

### 2. Embedded Rust API (`varta-core`) untuk Branch & SSI (`M14` + `M15`)
```rust
use varta_core::{DurabilityMode, Engine, EngineConfig, IsolationLevel, QueryLanguage};
use varta_query::Params;
use varta_security::{Credentials, SecretString};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Memory,
        ..EngineConfig::default()
    })
    .await?;

    let pw = SecretString::new("owner-pass-123");
    engine.bootstrap_owner("admin", &pw)?;
    let session = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: pw,
        })
        .await?;

    session
        .query_with_language(
            "CREATE TABLE accounts (id BIGINT PRIMARY KEY, balance BIGINT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await?;

    // Transaksi Serializable (SSI / anti write-skew, SQLSTATE 40001 jika konflik)
    let mut txn = session
        .begin_with_isolation(IsolationLevel::Serializable)
        .await?;
    txn.query_with_language(
        "INSERT INTO accounts (id, balance) VALUES (1, 100);",
        Params::new(),
        QueryLanguage::Sql,
    )
    .await?;
    let seq1 = txn.commit().await?;

    // Copy-on-Write Branch: mutasi di branch terisolasi dari main & tidak masuk CDC main
    session.create_branch("what_if", None)?;
    session
        .query_on_branch(
            "what_if",
            "UPDATE accounts SET balance = 250 WHERE id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await?;

    // Inspeksi diff & konflik terhadap parent (read-only)
    let diffs = session.diff_branch("what_if")?;
    println!("Branch diffs: {diffs:?}");

    // Query historis pada sequence sebelumnya
    let hist = session
        .query_with_language(
            &format!("SELECT id, balance FROM accounts AS OF SYSTEM TIME {seq1} WHERE id = 1;"),
            Params::new(),
            QueryLanguage::Sql,
        )
        .await?;
    println!("Historical row: {hist:?}");

    session.drop_branch("what_if")?;
    Ok(())
}
```

---

## B.4. Menggunakan Remote SDK (`varta-client`, Python, TypeScript)

### 1. Async Rust SDK (`varta-client`)
```rust
use std::collections::BTreeMap;
use std::time::Duration;
use varta_client::VartaClient;
use varta_protocol::QueryLanguage;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ca_pem = std::fs::read("/var/lib/vartadb-demo/tls.crt")?;
    let mut client = VartaClient::connect_with_timeout(
        "https://127.0.0.1:7443",
        Some(&ca_pem),
        Some(Duration::from_secs(10)),
    )?;
    client.login("admin", "Ganti-Password-Kuat-Anda!").await?;

    let txn_id = client.begin_transaction().await?;
    client
        .txn_query_with_language(
            &txn_id,
            r#"users.where(_id == "u1").update({"age": 31})"#,
            BTreeMap::new(),
            QueryLanguage::VartaQl,
        )
        .await?;
    let commit_seq = client.commit_transaction(&txn_id).await?;
    println!("Committed seq: {commit_seq}");

    let mut sql_params = BTreeMap::new();
    sql_params.insert("1".to_string(), serde_json::json!(25));
    let rows = client
        .query_with_language(
            "SELECT _id, name FROM users WHERE age >= $1",
            sql_params,
            QueryLanguage::Sql,
        )
        .await?;
    println!("SQL rows: {rows:?}");

    client.logout().await?;
    Ok(())
}
```

### 2. Python & TypeScript SDK (`VartaDB-Connector`)
Untuk contoh lengkap **Python**, **TypeScript/JS**, **Go**, **Java**, **PHP**, termasuk transaksi `Serializable` dengan retry otomatis pada `SQLSTATE 40001` dan verifikasi TLS CA, lihat dokumentasi resmi di repositori [VartaDB-Connector](https://github.com/vartadb/VartaDB-Connector/blob/main/docs/CONNECTORS_DEVELOPER_GUIDE.id.md).
