# Panduan Lengkap VartaDB — Administrator & User

Dokumen ini berisi panduan praktis **VartaDB** (Phase 2 Production Candidate) yang dibagi menjadi dua bagian:
- **Bagian A — Administrator:** Install, inisialisasi, menjalankan server TLS 1.3, manajemen operasional (user/RBAC, checkpoint, monitoring `/v1/metrics`, backup & PITR restore), serta troubleshooting.
- **Bagian B — User & Developer:** Penggunaan CLI (`vartadb query`, `vartadb shell`), sintaks VQL (CRUD, `join`, `group_by`, `agg`, `union`), transaksi, serta SDK (Rust, Python, TypeScript/JS, dan Embedded Engine).

> **Catatan:** Untuk prosedur respons insiden mendalam, lihat juga [runbook.md](runbook.md) dan daftar batasan di [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md).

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
- `init` — Inisialisasi direktori data & kunci enkripsi baru
- `serve` — Menjalankan server HTTP/TLS `/v1`
- `query` — Menjalankan satu VQL atau skrip `.vql` batch (`--file`)
- `shell` — REPL VQL interaktif dengan transaksi
- `backup` — Membuat backup terenkripsi + arsip WAL
- `restore` — Memulihkan backup (mendukung PITR `--to-seq`)
- `inspect` — Inspeksi read-only manifest, checkpoint, dan WAL

---

## A.2. Inisialisasi Direktori Data & Kunci Enkripsi

`vartadb init` membuat direktori data, menghasilkan kunci master `XChaCha20-Poly1305` 256-bit dengan izin `0o600` (hanya pemilik yang boleh baca/tulis), dan menulis manifest awal:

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

## A.4. Manage (Operasional Harian)

### 1. Health, Readiness & Prometheus Metrics
```sh
# Liveness & readiness probe
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/health
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/ready

# Metrik Prometheus (active_snapshots, latest_commit_seq, write_disabled, ready)
curl --cacert /var/lib/vartadb-demo/tls.crt https://127.0.0.1:7443/v1/metrics
```

### 2. Membuat User & Mengatur RBAC
VartaDB menggunakan **deny-by-default RBAC** per koleksi (`read`, `write`, `ddl`, `backup`, `admin`). Login sebagai `admin` terlebih dahulu untuk mendapatkan bearer token, lalu buat user baru melalui `POST /v1/admin/users`:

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

# Membuat backup konsisten (menyertakan arsip WAL untuk PITR)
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

---

## A.5. Troubleshoot (Masalah Umum)

| Gejala / Error | Penyebab | Tindakan Admin |
|---|---|---|
| `Forbidden: key file ... insecure permissions` atau `must not be a symlink` | Izin file kunci terlalu terbuka (mis. `0644`) atau path berupa symlink | Pastikan file kunci adalah file reguler dan jalankan `chmod 600 <key-file>`. |
| `Forbidden: plaintext binding on non-loopback address is forbidden` | Menjalankan `vartadb serve --bind 0.0.0.0:...` tanpa `--tls-cert` dan `--tls-key` | Wajib sertakan `--tls-cert` dan `--tls-key` untuk bind non-loopback. |
| `StorageError` / `write_disabled` atau `UNKNOWN_COMMIT` | Disk penuh atau kegagalan `fsync` saat commit WAL | 1) Kosongkan ruang disk. 2) Hentikan server (`Ctrl-C`/`SIGTERM`). 3) Cek `vartadb inspect`. 4) Restart server (torn write di akhir WAL akan dipangkas otomatis). |
| `Corruption` saat startup / `inspect` | Kerusakan CRC32 atau tag AEAD pada bagian interior WAL/checkpoint, atau salah `master.key` | Pastikan `master.key` benar. Jika file rusak di interior (fail-closed), **jangan** paksa jalan; restore dari backup terverifikasi ke direktori baru. |
| `ResourceLimit` / query lambat | Query melakukan `CollectionScan` penuh atau melewati batas sort memori | Jalankan `explain <query>` lalu buat index dengan `create index <koleksi>.<field>`. |

Detail langkah insiden lengkap tersedia di [runbook.md](runbook.md).

---

# Bagian B: Panduan User & Developer

## B.1. Menjalankan VQL via CLI (`vartadb query`)

### 1. CRUD Dasar (Create, Read, Update, Delete)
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

# 2. Insert (Create)
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.insert({"_id": "u1", "name": "Alice", "age": 30})'

# 3. Read (PK lookup & pipeline query)
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.get("u1")'

./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.where(age >= 18).select(_id, name, age).sort(age asc).limit(10)'

# 4. Update & Delete (wajib menyertakan .where(...))
./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.where(_id == "u1").update({"age": 31})'

./target/release/vartadb query \
  --url https://127.0.0.1:7443 --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin --password-file /var/lib/vartadb-demo/owner.pw \
  --vql 'users.where(_id == "u1").delete()'
```

### 2. Query Lanjutan P2 (`join`, `group_by`, `agg`, `union`, `explain`)
```sh
# Join + Group By + Agregasi + Sort
orders.where(status == "paid").join(users, customer_id == _id).group_by(name).agg(total = sum(amount), cnt = count()).sort(total desc)

# Union dua pipeline
orders_eu.where(total >= 10).union(orders_us.where(total >= 10))

# Cek rencana eksekusi
explain users.where(age >= 18).sort(age desc)
```

### 3. Menjalankan Skrip Batch (`.vql`)
```sh
./target/release/vartadb query \
  --url https://127.0.0.1:7443 \
  --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin \
  --password-file /var/lib/vartadb-demo/owner.pw \
  --file ./docs/spec/vql_p1_fixtures.vql
```

---

## B.2. Interactive Shell (`vartadb shell`)

Gunakan `vartadb shell` untuk menjalankan query dan transaksi multi-statement secara interaktif:

```sh
./target/release/vartadb shell \
  --url https://127.0.0.1:7443 \
  --ca-cert /var/lib/vartadb-demo/tls.crt \
  --username admin \
  --password-file /var/lib/vartadb-demo/owner.pw
```

Contoh sesi di dalam shell:
```text
vql> begin
vql(txn)> users.insert({"_id": "u2", "name": "Bob", "age": 25})
vql(txn)> users.where(_id == "u1").update({"age": 32})
vql(txn)> commit
vql> .exit
```

---

## B.3. Menggunakan SDK

### 1. Async Rust SDK (`varta-client`)
```rust
use std::collections::BTreeMap;
use varta_client::VartaClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ca_pem = std::fs::read("/var/lib/vartadb-demo/tls.crt")?;
    let mut client = VartaClient::connect("https://127.0.0.1:7443", Some(&ca_pem))?;
    client.login("admin", "Ganti-Password-Kuat-Anda!").await?;

    let txn_id = client.begin_transaction().await?;
    client
        .txn_query(
            &txn_id,
            r#"users.where(_id == "u1").update({"age": 31})"#,
            BTreeMap::new(),
        )
        .await?;
    let commit_seq = client.commit_transaction(&txn_id).await?;
    println!("Committed seq: {commit_seq}");

    client.logout().await?;
    Ok(())
}
```

### 2. Python SDK (`sdks/python`)
```python
from vartadb import VartaClient

client = VartaClient(
    "https://127.0.0.1:7443",
    ca_cert_path="/var/lib/vartadb-demo/tls.crt",
)
client.login("admin", "Ganti-Password-Kuat-Anda!")

txn_id = client.begin_transaction()
client.txn_query(txn_id, 'users.insert({"_id": "u3", "name": "Citra", "age": 27})')
seq = client.commit_transaction(txn_id, request_id="req-py-001")
print("Committed seq:", seq)

# Streaming CDC setelah seq 0
events = client.cdc_since(after_seq=0, limit=50)
print("CDC events:", events)
client.logout()
```

### 3. TypeScript / JavaScript SDK (`sdks/typescript`)
```ts
import { VartaClient } from "@vartadb/client";

const client = new VartaClient("https://127.0.0.1:7443");
await client.login("admin", "Ganti-Password-Kuat-Anda!");

const txnId = await client.beginTransaction();
await client.txnQuery(txnId, 'users.insert({"_id": "u4", "name": "Dian", "age": 29})');
const seq = await client.commitTransaction(txnId, "req-ts-001");
console.log("Committed seq:", seq);

await client.logout();
```

### 4. Embedded Rust Engine (`varta-core`)
```rust
use varta_core::{DurabilityMode, Engine, EngineConfig};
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

    session.query("create collection accounts", Params::new()).await?;

    let mut txn = session.begin().await?;
    txn.query(r#"accounts.insert({"_id": "a1", "balance": 100})"#, Params::new()).await?;
    txn.query(r#"accounts.insert({"_id": "a2", "balance": 50})"#, Params::new()).await?;
    let commit_seq = txn.commit().await?;
    println!("Committed at seq {commit_seq}");

    let res = session.query("accounts.sort(balance desc)", Params::new()).await?;
    println!("Result: {res:?}");
    Ok(())
}
```
