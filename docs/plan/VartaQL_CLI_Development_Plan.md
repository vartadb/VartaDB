# Plan Pengembangan Aplikasi VartaQL CLI (`vartaql` / `vartadb`)

**Versi:** `1.0` | **Tanggal:** `2026-12-11` | **Status:** `PROPOSED` *(Siap ditinjau owner sebelum implementasi `CLI-01`)*  
**Acuan Utama:** [VartaDB_PRD_V5.md](VartaDB_PRD_V5.md) (`v1.6` §7, §7B `LS01–LS18`, `VQL13`, §8–§9 `SEC-01..12`), [VartaQL_Language_Specification_v0.4.md](../spec/vartaql-v0.4/VartaQL_Language_Specification_v0.4.md), [crates/varta-cli/src/main.rs](../../crates/varta-cli/src/main.rs), [crates/varta-client/src/lib.rs](../../crates/varta-client/src/lib.rs), & [crates/varta-server/src/lib.rs](../../crates/varta-server/src/lib.rs)

---

## 1. Tujuan, Posisi Arsitektur & Inventaris Saat Ini

Aplikasi **VartaQL CLI** (`vartaql`, sekaligus terintegrasi sebagai peningkatan dari binary `vartadb` di `crates/varta-cli`) menyediakan **satu antarmuka terminal interaktif dan non-interaktif** untuk:
1. Menjalankan perintah **VartaQL** (default) maupun **SQL S1/S2** (termasuk multiline REPL, parameter binding, formatting tabel/JSON/CSV, tab-autocomplete skema, dan transaksi).
2. Menjalankan **seluruh fungsi administratif jarak jauh** terhadap `varta-server` melalui endpoint resmi `/v1` over **TLS 1.3** — **tidak pernah** mengakses direktori WAL/segmen/kunci enkripsi secara langsung atau mem-bypass RBAC/kebijakan server (operasi offline `init`/`backup`/`restore`/`inspect` pada `vartadb` tetap dipertahankan sebagaimana mestinya).

### Inventaris Kemampuan Saat Ini vs Target CLI

| Area / Endpoint `varta-server` | Status Server (`varta-server`) | Status `varta-client` | Status `varta-cli` Saat Ini | Target Rencana CLI |
|---|---|---|---|---|
| Health / Ready / Capabilities (`GET /v1/health`, `/ready`, `/capabilities`) | `VERIFIED` | `health`, `ready` | Belum ada subcommand | `CLI-01`, `CLI-04` |
| Metrics (`GET /v1/metrics`) | `VERIFIED` | Belum ada | Belum ada | `CLI-01`, `CLI-04` |
| Auth (`POST /v1/auth/login`, `/oidc`, `/logout`) | `VERIFIED` | `login`, `login_oidc`, `logout` | Ada (`--password-file` / stdin) | Tambah profile + masked TTY prompt + OIDC (`CLI-02`) |
| Query & Txns (`/v1/query`, `/v1/transactions/*`) | `VERIFIED` | `query_with_language`, `begin`, `commit`, `rollback` | `query` & `shell` dasar (satu baris per input) | Tambah multiline `LS01`, `.param`, `.format`, `.timing`, `.dt` (`CLI-03`) |
| Idempotency Lookup (`GET /v1/idempotency/{request_id}`) | `VERIFIED` | Belum ada | Belum ada | `CLI-01`, `CLI-05` (`UNKNOWN_COMMIT` lookup) |
| Multi-Database (`/v1/databases`, `DELETE /v1/databases/{name}`, `X-Varta-Database`) | `VERIFIED` (`GAP-09`) | Belum ada | Belum ada (`--db` belum tersedia) | `CLI-01`, `CLI-02`, `CLI-04` (`db list/create/delete`, `.use`) |
| Catalog Schema (`GET /v1/catalog`) | `VERIFIED` | Belum ada | Belum ada | `CLI-01`, `CLI-03`, `CLI-04` (`catalog list/describe`, `.dt`) |
| Admin Users (`GET/POST /v1/admin/users`) | `VERIFIED` | Belum ada | Belum ada | `CLI-01`, `CLI-04` (`admin user list/create`) |
| Admin Audit, Checkpoint, Online Backup/Restore (`/v1/admin/*`) | `VERIFIED` | Belum ada | Hanya offline `backup`/`restore`/`inspect` | `CLI-01`, `CLI-04` (`admin audit/checkpoint/backup/restore`) |
| Query Contracts (`/v1/contracts`, `/{name}/{version}/execute`) | `VERIFIED` (`S06`) | Belum ada | Belum ada | `CLI-01`, `CLI-05` (`contract list/register/exec`) |
| Guarded Mutations (`/v1/mutations/*`) | `VERIFIED` (`S07`) | Belum ada | Belum ada | `CLI-01`, `CLI-05` (`mutation register/policy/preview/approve/execute`) |
| CDC Events (`GET /v1/cdc`) | `VERIFIED` | `cdc` | Belum ada | `CLI-04` (`cdc watch --after-seq`) |

> **Prinsip Single-Engine:** `crates/varta-cli` memakai `varta_client::VartaClient` dan `varta_protocol` DTO resmi. Tidak ada duplikasi parser eksekusi atau jalur admin rahasia di luar `/v1`.

---

## 2. Desain Command Surface (`vartaql` & `vartadb`)

Agar nyaman untuk penggunaan sehari-hari maupun skrip otomasi CI, `crates/varta-cli` akan menyediakan:
- Binary **`vartaql`**: default membuka **Interactive VartaQL Shell** bila dipanggil tanpa subcommand (atau menjalankan subcommand `exec`, `db`, `catalog`, `admin`, `contract`, `mutation`, `cdc`, `profile`, `health`, `capabilities`).
- Binary **`vartadb`**: mempertahankan 100% kompatibilitas subcommand eksisting (`init`, `serve`, `query`, `shell`, `backup`, `restore`, `inspect`) serta mewarisi subcommand administratif baru (`admin`, `db`, `catalog`, `contract`, `mutation`, `profile`).

### 2.1. Interactive VartaQL/SQL Shell (`vartaql` / `vartadb shell`)

- **Multiline Parser-Complete Accumulation (`LS01`):** Input terakumulasi lintas baris (`...>` prompt) hingga statement lengkap atau pengguna membatalkan baris dengan `Ctrl+C` (perintah terpotong tidak dieksekusi setengah jalan; **tidak** memakai baris kosong sebagai delimiter blok).
- **Meta-Commands Dot (`.`) Interaktif:**
  - `.help` — Tampilkan bantuan lengkap meta-command & shortcut.
  - `.language vartaql|sql` — Ganti bahasa aktif di sesi REPL.
  - `.use <database>` — Ganti target `X-Varta-Database` dan segarkan metadata `/v1/catalog` untuk autocomplete.
  - `.dt` / `.collections` — Daftar koleksi/tabel dari `/v1/catalog`.
  - `.describe <collection>` — Tampilkan skema kolom, `Optional` vs `Nullable`, dan daftar indeks.
  - `.param set <name> <json_value>` / `.param list` / `.param clear` — Kelola parameter terikat (`$min_age`, `$1`) secara aman (**tanpa interpolasi string**).
  - `.format table|json|csv|vertical` — Pilih format tampilan hasil (`table` ASCII/Unicode box-drawing default untuk TTY, `json` saat pipe/non-TTY).
  - `.timing on|off` — Tampilkan waktu eksekusi & jumlah baris (`total_rows` / `affected`).
  - `.begin` / `.commit [request_id]` / `.rollback` — Kontrol transaksi MVCC langsung dari shell.
  - `.explain <statement>` — Tampilkan physical plan tanpa mengeksekusi mutasi.
  - `.quit` / `.exit` — Logout aman (`POST /v1/auth/logout`) dan keluar.
- **Ergonomi Terminal (`#![forbid(unsafe_code)]`):** History perintah (meredaksi kata sandi/token sebelum disimpan), tab-completion kontekstual (keyword VartaQL/SQL + nama koleksi/kolom dari `/v1/catalog`), dan penanganan `Ctrl+C` (membatalkan baris/query aktif tanpa membunuh server).

### 2.2. Non-Interactive Query & Script Execution (`vartaql exec` / `vartadb query`)

```sh
# 1. Pakai profil tersimpan + database spesifik + parameter terikat
vartaql exec --profile prod --db ecommerce \
  --param min_total=100000 --format table \
  'orders.where(total >= $min_total).sort(total desc).take(20).select(_id, customer, total)'

# 2. Eksekusi skrip .vql / .sql dengan fail-fast dan output JSON terstruktur
vartaql exec --profile local --language sql --file migrations/seed.sql --format json --timeout-ms 15000

# 3. Pengecekan versi bahasa eksplisit (LS18)
vartaql exec --profile local --language-version 0.4 'users.where(true).take(5)'
```

### 2.3. Fungsi Administratif Jarak Jauh (`vartaql admin` / `vartadb admin`)

Seluruh perintah admin mengirim bearer token principal terautentikasi dan diaudit di `ChainedAuditLog`:

| Grup | Contoh Perintah | Endpoint `/v1` |
|---|---|---|
| **Connection Profile** | `vartaql profile add local --url https://127.0.0.1:7443 --ca-cert ./server.crt --user admin --db default`<br>`vartaql profile list` / `vartaql profile remove local` | Lokal (`~/.config/vartadb/profiles.toml`, `0600`) |
| **Diagnostics** | `vartaql health --profile prod`<br>`vartaql ready --profile prod`<br>`vartaql capabilities --profile prod`<br>`vartaql metrics --profile prod` | `GET /v1/health`, `/ready`, `/capabilities`, `/metrics` |
| **Multi-Database** | `vartaql db list --profile prod`<br>`vartaql db create ledger --profile prod`<br>`vartaql db delete sandbox --profile prod` *(konfirmasi nama DB)* | `GET/POST /v1/databases`, `DELETE /v1/databases/{name}` |
| **Catalog & Schema** | `vartaql catalog list --db ledger`<br>`vartaql catalog describe orders --db ledger` | `GET /v1/catalog` |
| **Users & Audit** | `vartaql admin user list`<br>`vartaql admin user create svc_bi --role reader` *(prompt password tersembunyi)*<br>`vartaql admin audit --limit 50` | `GET/POST /v1/admin/users`, `GET /v1/admin/audit` |
| **Storage Operations** | `vartaql admin checkpoint --profile prod`<br>`vartaql admin backup --name daily_20261211`<br>`vartaql admin restore --backup-name daily_20261211 --target-db restored_drill [--to-seq 1200]` | `POST /v1/admin/checkpoint`, `/v1/admin/backup`, `/v1/admin/restore` |
| **Query Contracts** | `vartaql contract list`<br>`vartaql contract register --file contracts/get_orders.vql`<br>`vartaql contract exec get_orders 1 --param status='"paid"'` | `GET/POST /v1/contracts`, `POST /v1/contracts/{name}/{version}/execute` |
| **Guarded Mutations** | `vartaql mutation register --file mut/cleanup.json`<br>`vartaql mutation policy orders --require-guarded true`<br>`vartaql mutation preview cleanup 1 --param ...`<br>`vartaql mutation approve <preview_id>`<br>`vartaql mutation execute <preview_id> [--request-id <uuid>]` | `/v1/mutations/register`, `/policy/{coll}`, `/{name}/{ver}/preview`, `/previews/{id}/approve`, `/previews/{id}/execute` |
| **CDC & Idempotency** | `vartaql cdc watch --after-seq 0 --limit 100 --follow`<br>`vartaql idempotency lookup <request_id>` | `GET /v1/cdc`, `GET /v1/idempotency/{request_id}` |

---

## 3. Profil Koneksi & Kebijakan Keamanan (`SEC-01..12`, `LS14`)

1. **TLS 1.3 Wajib (`SEC-01`):** Non-loopback `http://` ditolak fail-closed di `varta-client`. Koneksi loopback plaintext memerlukan flag eksplisit dan menampilkan peringatan.
2. **Tanpa Password di Argumen CLI atau File Profil (`SEC-02`, `SEC-04`):**
   - `profiles.toml` berizin `0600` (POSIX) dan hanya boleh menyimpan `url`, `ca_cert`, `database`, `username`, `default_language`, `timeout_ms` — **dilarang keras menyimpan password atau bearer token**.
   - Resolusi kredensial berurutan: `--password-file` (validasi izin file terproteksi `0600`) → `VARTADB_PASSWORD` env var → **prompt interaktif tersembunyi (TTY no-echo)** → `--oidc-token-file` (`/v1/auth/oidc`) → stdin (`--password-stdin`).
3. **Hygiene Riwayat & Log (`SEC-09`):** History REPL tidak pernah menyimpan token/kredensial; pesan error menampilkan `code`, `message`, dan `request_id` tanpa membocorkan stack trace internal.
4. **Konfirmasi Aksi Berisiko & `UNKNOWN_COMMIT` (`LS14`):**
   - `db delete`, `admin restore`, dan `mutation execute` di mode interaktif mewajibkan konfirmasi eksplisit (atau `--yes` pada otomasi non-interaktif setelah operator mengecek preview/target).
   - Jika koneksi terputus saat `commit` atau `mutation execute`, CLI mencetak `request_id` dan perintah langsung `vartaql idempotency lookup <request_id>` — **tidak pernah** mengulang commit secara otomatis.

---

## 4. Roadmap Fase Implementasi (`CLI-01` s.d. `CLI-06`)

> **Dependensi & Tata Kelola:** Seluruh implementasi mengikuti `#![forbid(unsafe_code)]`, memverifikasi lisensi crate baru lewat `cargo deny check` / `deny.toml` (mis. `rustyline` / `rpassword` / `comfy-table` / `toml`, atau implementasi ringan zero-bloat), dan menyertakan test positif, negatif, keamanan, serta regression test di setiap fase. Pekerjaan dapat berjalan selaras dengan atau setelah stabilisasi parser `VQL03+` tanpa mengubah semantik engine.

| Fase | Dependensi | Lingkup & Deliverables | Kriteria Penerimaan |
|---|---|---|---|
| **`CLI-01`**<br>Client SDK & Protocol Coverage | Baseline `v0.1.0-alpha` (`511edc7`) | Lengkapi `crates/varta-client` agar mendukung penuh header `X-Varta-Database` (`set_database`), `/v1/databases` (`list/create/delete`), `/v1/catalog`, `/v1/capabilities`, `/v1/metrics`, `/v1/idempotency/{id}`, `/v1/admin/*`, `/v1/contracts/*`, dan `/v1/mutations/*`, plus `language_version` opsional. | Seluruh method baru memiliki unit & server integration test (`varta-server` live TLS test); `cargo clippy -- -D warnings` & `cargo test -p varta-client` lulus. |
| **`CLI-02`**<br>Profiles, Auth & Multi-DB Manager | `CLI-01` | Subcommand `profile add/list/remove` (`~/.config/vartadb/profiles.toml` `0600`), TTY no-echo password prompt, `--oidc-token-file`, flag global `--profile`, `--db`, `--timeout-ms`, dan penolakan non-loopback `http://`. | Test negatif: file `profiles.toml` menolak password, file key/password terlalu permisif (`0644`) ditolak/diperingatkan, OIDC & TLS CA validation teruji. |
| **`CLI-03`**<br>Rich Interactive VartaQL/SQL REPL & Binary `vartaql` | `CLI-02`, `VQL03` *(multiline/completeness)* | Tambah `[[bin]] name = "vartaql"` di `crates/varta-cli`; multiline completeness loop (`LS01`), formatter hasil (`table`, `json`, `csv`, `vertical`), `.language`, `.use`, `.dt`, `.describe`, `.param`, `.timing`, `.explain`, `.begin/.commit/.rollback`, history ter-redact & tab-completion dari `/v1/catalog`. | Test interaktif PTY/piped (`varta-cli` integration tests): multiline statement, `.param` binding, output modes, Ctrl+C abort bersih, logout saat exit. |
| **`CLI-04`**<br>Administrative CLI Suite | `CLI-02` | Implementasi `db list/create/delete`, `catalog list/describe`, `admin user list/create`, `admin audit`, `admin checkpoint`, `admin backup`, `admin restore`, `cdc watch [--follow]`, `health/ready/capabilities/metrics`. | E2E test melawan `varta-server` TLS nyata: user `reader` ditolak untuk `db create`/`admin user`/`backup` (`FORBIDDEN`, non-zero exit code); `owner`/`admin` berhasil semua skenario termasuk PITR backup/restore. |
| **`CLI-05`**<br>Contracts & Guarded Mutations CLI | `CLI-01`, `CLI-04` | Implementasi `contract list/register/exec` dan `mutation register/policy/preview/approve/execute`, plus `idempotency lookup` dan konfirmasi interaktif untuk operasi destruktif. | Test `L18–L20` via CLI: raw `UPDATE`/`DELETE` pada koleksi terproteksi ditolak; workflow `preview` -> `approve` -> `execute` (beda user SoD) berhasil; `replay` / `stale preview` mengembalikan `CONFLICT` & non-zero exit. |
| **`CLI-06`**<br>Hardening, Cross-Platform & Dokumentasi | `CLI-01..CLI-05` | Audit dependensi (`cargo deny`/`audit`), test exit-code skrip CI (`exec`), build macOS/Linux/Windows via GitHub Actions, pembaruan [tutorial.md](../tutorial.md) & man/help CLI, serta L3 qualification report. | Seluruh `L1–L3` validation commands (`fmt`, `clippy`, `test --all-features`, `test --no-default-features`, `--release`, CI 3 OS) **PASS**. |

---

## 5. Kesenjangan API Server (`API_GAP`) & Mitigasi

Seluruh fitur utama pada rencana di atas **sudah memiliki endpoint resmi** di `crates/varta-server/src/lib.rs`. Hanya tiga perluasan administratif lanjutan berikut yang dicatat sebagai **`API_GAP` terpisah** (tidak dibuat workaround/bypass):

| Gap ID | Kebutuhan CLI Lanjutan | Status Server Saat Ini | Rencana Penanganan |
|---|---|---|---|
| `CLI-GAP-01` | `admin user revoke` / `update-role` / `delete` | Hanya `GET` dan `POST /v1/admin/users` | Ajukan rute `PATCH/DELETE /v1/admin/users/{username}` pada backlog server terpisah sebelum mengaktifkan subcommand tersebut; sebelumnya tampilkan `UNSUPPORTED_FEATURE`. |
| `CLI-GAP-02` | `admin query cancel <request_id>` / active queries list | Pembatalan via HTTP disconnect / deadline client | CLI `Ctrl+C` memutus request/timeout aktif secara lokal; listing/cancel lintas sesi memerlukan endpoint `GET /v1/admin/queries` & `POST .../cancel` nanti. |
| `CLI-GAP-03` | Interactive multiline parser-completeness check lokal di CLI (`LS01`) | `varta-vql` memiliki `parse_statement` | `varta-cli` (atau helper ringan di `varta-vql`) dapat mengecek keseimbangan bracket/quote/completeness sebelum mengirim `/v1/query` tanpa menduplikasi eksekutor. |

---

## 6. Strategi Pengujian & Matriks Penerimaan (`VartaDB_Testing_Validation_Protocol.md`)

Setiap fase `CLI-01..CLI-06` wajib lulus:
1. **Unit & Contract Tests:** parsing argumen, validasi URL TLS/loopback, izin file `profiles.toml`/`password-file`, format rendering (`table`/`json`/`csv`), redaksi secret di logs/history.
2. **E2E Server Integration Tests (TLS 1.3 Real Server):** siklus penuh `db create` -> `.use` -> VartaQL & SQL CRUD -> `.param` -> `contract exec` -> `mutation preview/approve/execute` -> `admin backup/restore` -> `admin audit` -> `cdc watch`.
3. **Negative & Security Tests (`SEC-01..12`):** penolakan `http://` remote, token kedaluwarsa (`UNAUTHENTICATED`), principal tanpa izin (`FORBIDDEN` + exit code non-zero), bypass mutasi terproteksi ditolak, pembatalan `Ctrl+C` tidak memicu retry buta saat `UNKNOWN_COMMIT`.
4. **Standard Gates Sebelum Tandai Selesai:**
   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --all-features -- -D warnings
   cargo test --workspace --all-features
   cargo test --workspace --no-default-features
   cargo build --workspace --release
   python3 scripts/validate_governance.py --ci
   ```
