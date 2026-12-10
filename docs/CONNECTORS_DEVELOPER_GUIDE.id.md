# Panduan Developer & User Manual Connector VartaDB

> **Bahasa / Language:** **Bahasa Indonesia** | [English](CONNECTORS_DEVELOPER_GUIDE.md)

Dokumen ini adalah panduan lengkap (*end-to-end developer guide & user manual*) untuk seluruh SDK bahasa pemrograman, driver database standar (**JDBC** & **ODBC**), konektor **Business Intelligence** (**Power BI** & **Tableau**), serta konektor **Streaming & Orchestration** (**Apache Kafka**, **Apache Flink**, & **Apache Airflow**) pada **VartaDB**.

> **Status Engine & Cakupan Fitur:** Seluruh konektor berbicara secara eksklusif ke endpoint resmi VartaDB `/v1` HTTP JSON API di atas **TLS 1.3** (`SEC-01`). Tidak ada konektor yang mengakses direktori WAL, file data, atau kunci enkripsi secara langsung. Fitur yang masih berstatus `PLANNED` di [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md) tidak diklaim tersedia; untuk panduan CLI, admin server, dan pengenalan VartaQL/SQL, lihat [tutorial.md](tutorial.md).

---

## Daftar Isi

- [Bab 1 — Ringkasan Arsitektur & Matriks Connector](#bab-1--ringkasan-arsitektur--matriks-connector)
- [Bab 2 — Prasyarat & Menjalankan Server VartaDB (TLS 1.3)](#bab-2--prasyarat--menjalankan-server-vartadb-tls-13)
- [Bab 3 — Skenario Standar 1 Siklus End-to-End](#bab-3--skenario-standar-1-siklus-end-to-end)
- [Bab 4 — Panduan & Contoh Lengkap 1 Siklus: SDK Bahasa Pemrograman](#bab-4--panduan--contoh-lengkap-1-siklus-sdk-bahasa-pemrograman)
  - [4.1 Go (`sdks/go`)](#41-go-sdksgo)
  - [4.2 Java (`sdks/java`)](#42-java-sdksjava)
  - [4.3 PHP (`sdks/php`)](#43-php-sdksphp)
  - [4.4 C# / .NET 8 & ADO.NET (`sdks/dotnet`)](#44-c--net-8--adonet-sdksdotnet)
  - [4.5 Ruby (`sdks/ruby`)](#45-ruby-sdksruby)
  - [4.6 C11 & C++17 (`sdks/cpp`)](#46-c11--c17-sdkscpp)
  - [4.7 Rust (`crates/varta-client`)](#47-rust-cratesvarta-client)
  - [4.8 Python (`sdks/python`)](#48-python-sdkspython)
  - [4.9 TypeScript / JavaScript (`sdks/typescript`)](#49-typescript--javascript-sdkstypescript)
- [Bab 5 — Panduan & Contoh Lengkap 1 Siklus: Driver Database Standar](#bab-5--panduan--contoh-lengkap-1-siklus-driver-database-standar)
  - [5.1 JDBC Type-4 (`sdks/jdbc`)](#51-jdbc-type-4-sdksjdbc)
  - [5.2 Native ODBC 3.x (`sdks/odbc`)](#52-native-odbc-3x-sdksodbc)
- [Bab 6 — Panduan & Contoh Lengkap 1 Siklus: BI Connectors](#bab-6--panduan--contoh-lengkap-1-siklus-bi-connectors)
  - [6.1 Microsoft Power BI (`connectors/powerbi`)](#61-microsoft-power-bi-connectorspowerbi)
  - [6.2 Tableau (`connectors/tableau`)](#62-tableau-connectorstableau)
- [Bab 7 — Panduan & Contoh Lengkap 1 Siklus: Streaming & Orchestration](#bab-7--panduan--contoh-lengkap-1-siklus-streaming--orchestration)
  - [7.1 Apache Kafka Connect (`connectors/kafka`)](#71-apache-kafka-connect-connectorskafka)
  - [7.2 Apache Flink (`connectors/flink`)](#72-apache-flink-connectorsflink)
  - [7.3 Apache Airflow (`connectors/airflow`)](#73-apache-airflow-connectorsairflow)
- [Bab 8 — Penanganan Error (`ErrorCode`), Keamanan Produksi & Troubleshooting](#bab-8--penanganan-error-errorcode-keamanan-produksi--troubleshooting)

---

## Bab 1 — Ringkasan Arsitektur & Matriks Connector

Seluruh konektor VartaDB memakai kontrak API `/v1` yang seragam melalui HTTPS/TLS 1.3:

```text
  Aplikasi / BI / Pipeline (Go, Java, PHP, .NET, Ruby, C/C++, Python, TS, Rust, JDBC, ODBC, Power BI, Tableau, Kafka, Flink, Airflow)
        │
        │  HTTPS / TLS 1.3 (Bearer Token + Header X-Varta-Database)
        ▼
  varta-server (/v1)
    ├── GET  /v1/health, /v1/ready, /v1/capabilities, /v1/metrics
    ├── POST /v1/auth/login, /v1/auth/oidc, /v1/auth/logout
    ├── GET/POST/DELETE /v1/databases
    ├── GET  /v1/catalog
    ├── POST /v1/query                       (language: "vartaql" | "sql")
    ├── POST /v1/transactions, /{id}/query, /{id}/commit, /{id}/rollback
    ├── GET  /v1/idempotency/{request_id}
    └── GET  /v1/cdc?after_seq=...&limit=...
        │
        ▼
  varta-core / varta-ir / varta-storage (WAL + XChaCha20-Poly1305)
```

### Matriks Seluruh Connector

| Kategori | Connector | Lokasi Repo | Runtime / Dependensi | Multi-DB (`X-Varta-Database`) | Bahasa Query | Perintah Test Terverifikasi |
|---|---|---|---|---|---|---|
| Language SDK | **Rust** | [crates/varta-client](../crates/varta-client) | Rust 1.100+, `reqwest` + `rustls` | Lewat HTTP header/URL default | `vartaql`, `sql` | `cargo test -p varta-client` |
| Language SDK | **Python** | [sdks/python](../sdks/python) | Python 3.9+ (stdlib `urllib`, `ssl`) | Server default (`_request` dapat diperluas) | `vartaql`, `sql` | `PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests` |
| Language SDK | **TypeScript / JS** | [sdks/typescript](../sdks/typescript) | Node 18+ / Browser (`fetch`) | Server default | `vartaql`, `sql` | `npm --prefix sdks/typescript run typecheck` |
| Language SDK | **Go** | [sdks/go](../sdks/go) | Go 1.21+ (stdlib `net/http`, `crypto/tls`) | Ya (`WithDatabase` / `SetDatabase`) | `vartaql`, `sql` | `cd sdks/go && go test -v ./...` |
| Language SDK | **Java** | [sdks/java](../sdks/java) | Java 17+ (`java.net.http.HttpClient`) | Ya (`setDatabase` + CRUD DB) | `vartaql`, `sql` | `javac` + `java io.vartadb.client.VartaClientTest` |
| Language SDK | **PHP** | [sdks/php](../sdks/php) | PHP 8.1+ + `ext-curl`, `ext-json` | Ya (`setDatabase` + CRUD DB) | `vartaql`, `sql` | `php sdks/php/tests/run_tests.php` |
| Language SDK | **C# / .NET 8 + ADO.NET** | [sdks/dotnet](../sdks/dotnet) | .NET 8 SDK (`HttpClient`, `DbConnection`) | Ya (`SetDatabase` / `ChangeDatabase` + CRUD DB) | `vartaql`, `sql` | `dotnet test sdks/dotnet/VartaDB.Client.Tests/VartaDB.Client.Tests.csproj` |
| Language SDK | **Ruby** | [sdks/ruby](../sdks/ruby) | Ruby 2.6+ / 3.x (stdlib `net/http`, `openssl`) | Ya (`database=` + CRUD DB) | `vartaql`, `sql` | `ruby sdks/ruby/test/test_client.rb` |
| Language SDK | **C11 & C++17** | [sdks/cpp](../sdks/cpp) | C11 / C++17 + `libcurl` + OpenSSL | Ya (`set_database` + `list_databases`) | `vartaql`, `sql` | `cd sdks/cpp && make test` |
| DB Driver | **JDBC Type-4** | [sdks/jdbc](../sdks/jdbc) | Java 17+ + `sdks/java` | Ya (`jdbc:vartadb://.../db` & `setCatalog`) | `sql` (default), `vartaql` | `javac` + `java io.vartadb.jdbc.VartaJdbcTest` |
| DB Driver | **ODBC 3.x Native** | [sdks/odbc](../sdks/odbc) | C11 + `unixODBC` + `libcurl` | Ya (`Database=...` di DSN / conn string) | `sql` (default), `vartaql` | `cd sdks/odbc && make test` |
| BI Tool | **Microsoft Power BI** | [connectors/powerbi](../connectors/powerbi) | Power Query SDK (`.mez`) atau ODBC | Ya (`VartaDB.Contents(url, db)`) | `sql`, `vartaql` | Validasi struktur + `VartaDB.query.pq` |
| BI Tool | **Tableau** | [connectors/tableau](../connectors/tableau) | Tableau Connector SDK + `sdks/jdbc` / ODBC | Ya (`connectionFields.xml` + JDBC catalog) | `sql` | Validasi XML (`dialect.tdd`, `manifest.xml`) |
| Streaming | **Apache Kafka** | [connectors/kafka](../connectors/kafka) | Java 17+ + `sdks/java` | Ya (`VartaKafkaConfig.database`) | `vartaql` + CDC | `javac` + `java io.vartadb.kafka.VartaKafkaConnectorTest` |
| Streaming | **Apache Flink** | [connectors/flink](../connectors/flink) | Java 17+ + `sdks/java` | Ya (`database` param) | `vartaql` + CDC | `javac` + `java io.vartadb.flink.VartaFlinkConnectorTest` |
| Orchestration | **Apache Airflow** | [connectors/airflow](../connectors/airflow) | Python 3.9+ + `sdks/python` | Koneksi target (`VartaDBHook`) | `sql`, `vartaql` + CDC | `PYTHONPATH=sdks/python:connectors/airflow python3 -m unittest discover -s connectors/airflow/tests -v` |

> **Verifikasi CI:** Seluruh konektor di atas terintegrasi pada workflow [ci.yml](../.github/workflows/ci.yml) (branch `phase-2.5-validation`, commit `a3d1efb`, CI Run `#48492249801` berstatus `4/4 success` di Ubuntu, macOS, dan Windows).

---

## Bab 2 — Prasyarat & Menjalankan Server VartaDB (TLS 1.3)

Sebelum menjalankan contoh 1 siklus pada bab-bab berikutnya, siapkan instance VartaDB lokal dengan TLS 1.3 aktif.

### 2.1. Build Binary Release

```sh
cargo build --workspace --release
```

### 2.2. Buat Direktori Data, Kunci Master, Password Owner & Sertifikat TLS 1.3

```sh
mkdir -p /tmp/vartadb-dev/{data,tls,backups}

# 1. Inisialisasi storage terenkripsi XChaCha20-Poly1305
./target/release/vartadb init \
  --data-dir /tmp/vartadb-dev/data \
  --key-file /tmp/vartadb-dev/master.key

# 2. Password akun owner awal (izin 0600, jangan kirim via CLI arg)
printf 'DevOwnerPass!2026\n' > /tmp/vartadb-dev/owner.pw
chmod 600 /tmp/vartadb-dev/owner.pw

# 3. Sertifikat TLS lokal dengan SAN 127.0.0.1 & localhost
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout /tmp/vartadb-dev/tls/server.key \
  -out /tmp/vartadb-dev/tls/server.crt \
  -days 30 \
  -subj "/CN=127.0.0.1" \
  -addext "subjectAltName=DNS:localhost,IP:127.0.0.1"
```

### 2.3. Jalankan Server VartaDB & Verifikasi Health

```sh
./target/release/vartadb serve \
  --data-dir /tmp/vartadb-dev/data \
  --key-file /tmp/vartadb-dev/master.key \
  --bind 127.0.0.1:7443 \
  --tls-cert /tmp/vartadb-dev/tls/server.crt \
  --tls-key /tmp/vartadb-dev/tls/server.key \
  --owner-user admin \
  --owner-password-file /tmp/vartadb-dev/owner.pw \
  --backup-root-dir /tmp/vartadb-dev/backups
```

Verifikasi di terminal baru:

```sh
curl --cacert /tmp/vartadb-dev/tls/server.crt https://127.0.0.1:7443/v1/health
# Output: {"status":"ok","version":"0.1.0-alpha"}
```

> **Peringatan Keamanan (`SEC-01`):**
> - Seluruh SDK/driver menolak `http://` untuk alamat non-loopback dengan kode error `08001` / `FORBIDDEN`.
> - Gunakan `https://` + CA pinning (`server.crt` atau CA produksi) untuk koneksi lintas host/produksi.
> - Jangan menyimpan password, bearer token, atau `master.key` di source code maupun log aplikasi.

---

## Bab 3 — Skenario Standar 1 Siklus End-to-End

Agar konsisten dan mudah dibandingkan, setiap contoh kode pada Bab 4, 5, dan 7 mengikuti **1 siklus lengkap 10 langkah**:

1. **Inisialisasi Client & TLS:** Konfigurasi `https://127.0.0.1:7443`, `caCertPath = /tmp/vartadb-dev/tls/server.crt`, dan timeout request (`15 detik`).
2. **Health & Capabilities Check:** Memastikan server siap (`GET /v1/health` / `capabilities`).
3. **Autentikasi Login:** `POST /v1/auth/login` untuk memperoleh bearer session token.
4. **Multi-Database:** Membuat/memilih database logis (mis. `ecommerce`) lewat header `X-Varta-Database` (untuk SDK/driver yang mendukung multi-DB).
5. **Schema / DDL (SQL):** Membuat tabel/koleksi `orders` (`CREATE TABLE IF NOT EXISTS orders ...`).
6. **Insert & Parameterized Query (SQL & VartaQL):** Memasukkan data awal serta membaca ulang dengan parameter binding (`$1`, `$name`) — tidak pernah string concatenation SQL.
7. **Update & Delete Terarah:** Memperbarui status dokumen dan menghapus baris uji menggunakan kondisi `WHERE` eksplisit.
8. **Transaksi MVCC + Idempotency + Rollback:** Membuka transaksi (`begin`), menyisipkan data, commit dengan `request_id` idempotent; disertai contoh cabang `rollback` bila terjadi error.
9. **Change Data Capture (CDC):** Polling perubahan terbaru melalui `/v1/cdc?after_seq=0&limit=50`.
10. **Error Handling & Logout/Close:** Menangkap `VartaError` (`code`, `message`, `request_id`) dan menutup sesi (`POST /v1/auth/logout`).

> **Catatan tentang Sintaks VartaQL vs SQL:**
> - **SQL (`"sql"`):** Mendukung placeholder `$1, $2` (atau `?` khusus JDBC) untuk `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE`, `JOIN`, `GROUP BY`.
> - **VartaQL (`"vartaql"`):** Mendukung koleksi bergaya Pythonic, misalnya `orders.insert($doc)` atau `orders.filter(status == $status).take(20)`.

---

## Bab 4 — Panduan & Contoh Lengkap 1 Siklus: SDK Bahasa Pemrograman

### 4.1. Go (`sdks/go`)

- **Lokasi modul:** `module github.com/vartadb/VartaDB/sdks/go` ([sdks/go/go.mod](../sdks/go/go.mod))
- **Prasyarat:** Go 1.21+ (tanpa dependensi eksternal).

```sh
# Jalankan unit test resmi Go SDK
cd sdks/go && go test -v ./...
```

#### Contoh Lengkap 1 Siklus (`main.go`)

```go
package main

import (
	"context"
	"errors"
	"fmt"
	"log"
	"os"
	"time"

	vartadb "github.com/vartadb/VartaDB/sdks/go"
)

func main() {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	caPath := "/tmp/vartadb-dev/tls/server.crt"
	password := os.Getenv("VARTADB_PASSWORD")
	if password == "" {
		password = "DevOwnerPass!2026"
	}

	// 1. Inisialisasi client TLS 1.3 + CA pinning + timeout
	client, err := vartadb.NewClient(
		"https://127.0.0.1:7443",
		vartadb.WithCACertFile(caPath),
		vartadb.WithTimeout(15*time.Second),
	)
	if err != nil {
		log.Fatalf("init client gagal: %v", err)
	}

	// 2. Health & Capabilities check
	health, err := client.Health(ctx)
	if err != nil {
		log.Fatalf("health check gagal: %v", err)
	}
	fmt.Printf("[Health] status=%s version=%s\n", health.Status, health.Version)

	// 3. Login
	loginResp, err := client.Login(ctx, "admin", password)
	if err != nil {
		log.Fatalf("login gagal: %v", err)
	}
	fmt.Printf("[Login] user=%s\n", loginResp.Username)
	defer func() {
		_ = client.Logout(context.Background())
	}()

	// 4. Multi-database: buat & pilih database 'ecommerce'
	if _, err := client.CreateDatabase(ctx, "ecommerce"); err != nil {
		var verr *vartadb.VartaError
		if !(errors.As(err, &verr) && verr.Code == "CONFLICT") {
			log.Fatalf("create database gagal: %v", err)
		}
	}
	client.SetDatabase("ecommerce")

	// 5. DDL Schema (SQL)
	if _, err := client.Query(ctx,
		`CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)`,
		nil, vartadb.LanguageSQL); err != nil {
		log.Fatalf("DDL gagal: %v", err)
	}

	// 6a. Insert terparameterisasi (SQL)
	if _, err := client.Query(ctx,
		`INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)`,
		map[string]any{"$1": "ord-101", "$2": "Budi", "$3": 250000, "$4": "pending"},
		vartadb.LanguageSQL); err != nil {
		log.Fatalf("insert SQL gagal: %v", err)
	}

	// 6b. Select dengan VartaQL
	vqlRes, err := client.Query(ctx,
		`orders.filter(status == $status).take(10)`,
		map[string]any{"status": "pending"},
		vartadb.LanguageVartaQL)
	if err != nil {
		log.Fatalf("select VartaQL gagal: %v", err)
	}
	fmt.Printf("[VartaQL Select] total_rows=%d rows=%v\n", vqlRes.TotalRows, vqlRes.Rows)

	// 7. Update terparameterisasi (SQL)
	upd, err := client.Query(ctx,
		`UPDATE orders SET status = $1 WHERE _id = $2`,
		map[string]any{"$1": "paid", "$2": "ord-101"},
		vartadb.LanguageSQL)
	if err != nil {
		log.Fatalf("update gagal: %v", err)
	}
	fmt.Printf("[Update] affected=%d\n", upd.Affected)

	// 8. Transaksi MVCC + Idempotency Request ID + Rollback Safety
	tx, err := client.BeginTransaction(ctx)
	if err != nil {
		log.Fatalf("begin tx gagal: %v", err)
	}
	if _, err := tx.Query(ctx,
		`INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)`,
		map[string]any{"$1": "ord-102", "$2": "Sari", "$3": 420000, "$4": "paid"},
		vartadb.LanguageSQL); err != nil {
		_ = tx.Rollback(ctx)
		log.Fatalf("tx query gagal (sudah rollback): %v", err)
	}
	commitSeq, err := tx.Commit(ctx, "go-cycle-ord-102")
	if err != nil {
		var verr *vartadb.VartaError
		if errors.As(err, &verr) && verr.Code == "UNKNOWN_COMMIT" {
			if existing, lerr := client.LookupRequestID(ctx, "go-cycle-ord-102"); lerr == nil && existing != nil {
				commitSeq = *existing
			}
		} else {
			log.Fatalf("commit gagal: %v", err)
		}
	}
	fmt.Printf("[Txn Commit] commit_seq=%d\n", commitSeq)

	// 9. Poll CDC Events
	cdc, err := client.CdcSince(ctx, 0, 50)
	if err != nil {
		log.Fatalf("cdc poll gagal: %v", err)
	}
	fmt.Printf("[CDC] events=%d latest_seq=%d\n", len(cdc.Events), cdc.LatestSeq)

	// 10. Hapus data uji & error handling
	del, err := client.Query(ctx,
		`DELETE FROM orders WHERE _id = $1`,
		map[string]any{"$1": "ord-101"},
		vartadb.LanguageSQL)
	if err != nil {
		log.Fatalf("delete gagal: %v", err)
	}
	fmt.Printf("[Delete] affected=%d (logout otomatis lewat defer)\n", del.Affected)
}
```

---

### 4.2. Java (`sdks/java`)

- **Package:** `io.vartadb.client` ([sdks/java/pom.xml](../sdks/java/pom.xml))
- **Prasyarat:** Java 17+ (`java.net.http.HttpClient`, tanpa dependensi eksternal).

```sh
# Compile & jalankan test resmi Java SDK
mkdir -p /tmp/vartadb-java-test
javac -d /tmp/vartadb-java-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/java/src/test/java/io/vartadb/client/*.java
java -cp /tmp/vartadb-java-test io.vartadb.client.VartaClientTest
```

#### Contoh Lengkap 1 Siklus (`VartaJavaCycleExample.java`)

```java
import io.vartadb.client.QueryLanguage;
import io.vartadb.client.VartaClient;
import io.vartadb.client.VartaException;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import java.util.Map;

public final class VartaJavaCycleExample {
    public static void main(String[] args) {
        String password = System.getenv().getOrDefault("VARTADB_PASSWORD", "DevOwnerPass!2026");

        // 1. Inisialisasi TLS 1.3 + CA Pinning + Timeout 15s
        VartaClient client = new VartaClient(
                "https://127.0.0.1:7443",
                Path.of("/tmp/vartadb-dev/tls/server.crt"),
                Duration.ofSeconds(15));

        try {
            // 2. Health & Capabilities check
            System.out.println("[Health] " + client.health());
            System.out.println("[Capabilities] " + client.capabilities());

            // 3. Login
            client.login("admin", password);

            // 4. Multi-database
            try {
                client.createDatabase("ecommerce");
            } catch (VartaException e) {
                if (!"CONFLICT".equals(e.getCode())) throw e;
            }
            client.setDatabase("ecommerce");

            // 5. DDL Schema
            client.query(
                    "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
                    Map.of(),
                    QueryLanguage.SQL);

            // 6. Insert SQL & Select VartaQL
            client.query(
                    "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                    Map.of("$1", "ord-201", "$2", "Andi", "$3", 175000, "$4", "pending"),
                    QueryLanguage.SQL);

            Map<String, Object> rows = client.query(
                    "orders.filter(status == $status).take(10)",
                    Map.of("status", "pending"),
                    QueryLanguage.VARTAQL);
            System.out.println("[VartaQL Select] " + rows);

            // 7. Update SQL
            client.query(
                    "UPDATE orders SET status = $1 WHERE _id = $2",
                    Map.of("$1", "paid", "$2", "ord-201"),
                    QueryLanguage.SQL);

            // 8. Transaksi AutoCloseable (rollback otomatis jika gagal sebelum commit)
            try (VartaClient.VartaTransaction tx = client.beginTransaction()) {
                tx.query(
                        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                        Map.of("$1", "ord-202", "$2", "Dewi", "$3", 310000, "$4", "paid"),
                        QueryLanguage.SQL);
                long commitSeq = tx.commit("java-cycle-ord-202");
                System.out.println("[Txn Commit] commit_seq=" + commitSeq);
            } catch (VartaException e) {
                if ("UNKNOWN_COMMIT".equals(e.getCode())) {
                    Long seq = client.lookupRequestId("java-cycle-ord-202");
                    System.out.println("[Reconciled Commit] seq=" + seq);
                } else {
                    throw e;
                }
            }

            // 9. Poll CDC
            Map<String, Object> cdc = client.cdcSince(0L, 50);
            List<?> events = (List<?>) cdc.getOrDefault("events", List.of());
            System.out.println("[CDC] events=" + events.size() + " latest_seq=" + cdc.get("latest_seq"));

            // 10. Cleanup row uji
            client.query("DELETE FROM orders WHERE _id = $1", Map.of("$1", "ord-201"), QueryLanguage.SQL);
        } catch (VartaException e) {
            System.err.printf("VartaError[%s] req=%s: %s%n", e.getCode(), e.getRequestId(), e.getMessage());
        } finally {
            if (client.getToken() != null) {
                client.logout();
            }
        }
    }
}
```

---

### 4.3. PHP (`sdks/php`)

- **Namespace:** `VartaDB\VartaClient`, `VartaDB\Transaction`, `VartaDB\VartaException` ([sdks/php/composer.json](../sdks/php/composer.json))
- **Prasyarat:** PHP 8.1+ dengan ekstensi `ext-curl` dan `ext-json`.

```sh
# Jalankan lint & test suite PHP SDK
php -l sdks/php/src/VartaClient.php sdks/php/src/Transaction.php sdks/php/src/VartaException.php
php sdks/php/tests/run_tests.php
```

#### Contoh Lengkap 1 Siklus (`cycle_example.php`)

```php
<?php

declare(strict_types=1);

require __DIR__ . '/sdks/php/src/VartaException.php';
require __DIR__ . '/sdks/php/src/Transaction.php';
require __DIR__ . '/sdks/php/src/VartaClient.php';

use VartaDB\VartaClient;
use VartaDB\VartaException;

$password = getenv('VARTADB_PASSWORD') ?: 'DevOwnerPass!2026';

// 1. Inisialisasi TLS 1.3 + CA cert
$client = new VartaClient(
    'https://127.0.0.1:7443',
    '/tmp/vartadb-dev/tls/server.crt',
    15.0
);

try {
    // 2. Health check
    $health = $client->health();
    echo "[Health] status={$health['status']}\n";

    // 3. Login
    $client->login('admin', $password);

    // 4. Multi-database
    try {
        $client->createDatabase('ecommerce');
    } catch (VartaException $e) {
        if ($e->errorCode !== 'CONFLICT') {
            throw $e;
        }
    }
    $client->setDatabase('ecommerce');

    // 5. DDL Schema (SQL)
    $client->query(
        'CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)',
        [],
        'sql'
    );

    // 6. Insert SQL & Select VartaQL
    $client->query(
        'INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)',
        ['$1' => 'ord-301', '$2' => 'Rina', '$3' => 150000, '$4' => 'pending'],
        'sql'
    );
    $res = $client->query(
        'orders.filter(status == $status).take(10)',
        ['status' => 'pending'],
        'vartaql'
    );
    echo "[VartaQL Select] total_rows=" . ($res['total_rows'] ?? 0) . "\n";

    // 7. Update
    $client->query(
        'UPDATE orders SET status = $1 WHERE _id = $2',
        ['$1' => 'paid', '$2' => 'ord-301'],
        'sql'
    );

    // 8. Transaksi + Idempotency + Rollback bila gagal
    $tx = $client->beginTransaction();
    try {
        $tx->query(
            'INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)',
            ['$1' => 'ord-302', '$2' => 'Fajar', '$3' => 275000, '$4' => 'paid'],
            'sql'
        );
        $commitSeq = $tx->commit('php-cycle-ord-302');
        echo "[Txn Commit] commit_seq={$commitSeq}\n";
    } catch (VartaException $e) {
        if ($e->errorCode === 'UNKNOWN_COMMIT') {
            $seq = $client->lookupRequestId('php-cycle-ord-302');
            echo "[Reconciled Commit] seq=" . var_export($seq, true) . "\n";
        } else {
            $tx->rollback();
            throw $e;
        }
    }

    // 9. Poll CDC
    $cdc = $client->cdcSince(0, 50);
    echo "[CDC] events=" . count($cdc['events'] ?? []) . " latest_seq=" . ($cdc['latest_seq'] ?? 0) . "\n";

    // 10. Cleanup
    $client->query('DELETE FROM orders WHERE _id = $1', ['$1' => 'ord-301'], 'sql');
} catch (VartaException $e) {
    fwrite(STDERR, "VartaError[{$e->errorCode}] req={$e->requestId}: {$e->getMessage()}\n");
} finally {
    if ($client->getToken() !== null) {
        $client->logout();
    }
}
```

---

### 4.4. C# / .NET 8 & ADO.NET (`sdks/dotnet`)

- **Namespace:** `VartaDB.Client` (`VartaClient`, `VartaTransaction`, `VartaDbConnection`)
- **Prasyarat:** .NET 8 SDK ([sdks/dotnet/VartaDB.Client/VartaDB.Client.csproj](../sdks/dotnet/VartaDB.Client/VartaDB.Client.csproj))

```sh
# Jalankan unit test resmi (.NET 8 + ADO.NET)
dotnet test sdks/dotnet/VartaDB.Client.Tests/VartaDB.Client.Tests.csproj
```

#### Contoh Lengkap 1 Siklus (`Program.cs` — Native Client + ADO.NET)

```csharp
using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using VartaDB.Client;

string caCert = "/tmp/vartadb-dev/tls/server.crt";
string password = Environment.GetEnvironmentVariable("VARTADB_PASSWORD") ?? "DevOwnerPass!2026";

// === Bagian A: Native VartaClient ===
using var client = new VartaClient("https://127.0.0.1:7443", caCert, TimeSpan.FromSeconds(15));
try
{
    var health = await client.HealthAsync();
    Console.WriteLine($"[Health] {health.Status} ({health.Version})");

    await client.LoginAsync("admin", password);

    try { await client.CreateDatabaseAsync("ecommerce"); }
    catch (VartaException ex) when (ex.Code == "CONFLICT") { }
    client.SetDatabase("ecommerce");

    await client.QueryAsync(
        "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        language: QueryLanguage.Sql);

    await client.QueryAsync(
        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        new Dictionary<string, object?> { ["$1"] = "ord-401", ["$2"] = "Lina", ["$3"] = 99000, ["$4"] = "pending" },
        QueryLanguage.Sql);

    var res = await client.QueryAsync(
        "orders.filter(status == $status).take(10)",
        new Dictionary<string, object?> { ["status"] = "pending" },
        QueryLanguage.VartaQL);
    Console.WriteLine($"[VartaQL Select] total_rows={res.TotalRows}");

    await client.QueryAsync(
        "UPDATE orders SET status = $1 WHERE _id = $2",
        new Dictionary<string, object?> { ["$1"] = "paid", ["$2"] = "ord-401" },
        QueryLanguage.Sql);

    await using (var tx = await client.BeginTransactionAsync())
    {
        await tx.QueryAsync(
            "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
            new Dictionary<string, object?> { ["$1"] = "ord-402", ["$2"] = "Eko", ["$3"] = 180000, ["$4"] = "paid" },
            QueryLanguage.Sql);
        ulong seq = await tx.CommitAsync("dotnet-cycle-ord-402");
        Console.WriteLine($"[Txn Commit] commit_seq={seq}");
    }

    var cdc = await client.CdcSinceAsync(0, 50);
    Console.WriteLine($"[CDC] events={cdc.Events.Count} latest_seq={cdc.LatestSeq}");

    await client.QueryAsync("DELETE FROM orders WHERE _id = $1",
        new Dictionary<string, object?> { ["$1"] = "ord-401" }, QueryLanguage.Sql);
}
finally
{
    if (client.Token is not null) await client.LogoutAsync();
}

// === Bagian B: ADO.NET (DbConnection / DbCommand / DbDataReader) ===
var connStr = $"Server=https://127.0.0.1:7443;Database=ecommerce;Username=admin;Password={password};CaCert={caCert};Language=sql;Timeout=15;";
await using var conn = new VartaDbConnection(connStr);
await conn.OpenAsync();

await using var cmd = conn.CreateCommand();
cmd.CommandText = "SELECT _id, customer, total FROM orders WHERE status = $1";
var p1 = cmd.CreateParameter();
p1.ParameterName = "$1";
p1.Value = "paid";
cmd.Parameters.Add(p1);

await using var reader = await cmd.ExecuteReaderAsync();
while (await reader.ReadAsync())
{
    Console.WriteLine($"[ADO.NET Row] {reader.GetString(0)} | {reader.GetString(1)} | {reader.GetInt64(2)}");
}

using var adoTx = conn.BeginTransaction();
await using var ins = conn.CreateCommand();
ins.Transaction = adoTx;
ins.CommandText = "DELETE FROM orders WHERE _id = $1";
var pDel = ins.CreateParameter();
pDel.ParameterName = "$1";
pDel.Value = "ord-402";
ins.Parameters.Add(pDel);
await ins.ExecuteNonQueryAsync();
adoTx.Commit();
```

---

### 4.5. Ruby (`sdks/ruby`)

- **Gem / Module:** `VartaDB::Client`, `VartaDB::Transaction`, `VartaDB::Error` ([sdks/ruby/vartadb.gemspec](../sdks/ruby/vartadb.gemspec))
- **Prasyarat:** Ruby 2.6+ / 3.x (stdlib `json`, `net/http`, `openssl`).

```sh
# Jalankan unit test resmi Ruby SDK
ruby sdks/ruby/test/test_client.rb
```

#### Contoh Lengkap 1 Siklus (`cycle_example.rb`)

```ruby
# frozen_string_literal: true

$LOAD_PATH.unshift(File.expand_path("sdks/ruby/lib", __dir__))
require "vartadb"

password = ENV.fetch("VARTADB_PASSWORD", "DevOwnerPass!2026")

# 1. Inisialisasi TLS 1.3 + CA Pinning
client = VartaDB::Client.new(
  "https://127.0.0.1:7443",
  ca_cert_path: "/tmp/vartadb-dev/tls/server.crt",
  timeout_seconds: 15.0
)

begin
  # 2. Health check
  puts "[Health] #{client.health}"

  # 3. Login
  client.login("admin", password)

  # 4. Multi-database
  begin
    client.create_database("ecommerce")
  rescue VartaDB::Error => e
    raise unless e.code == "CONFLICT"
  end
  client.database = "ecommerce"

  # 5. DDL Schema
  client.query(
    "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
    {}, "sql"
  )

  # 6. Insert SQL & Select VartaQL
  client.query(
    "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
    { "$1" => "ord-501", "$2" => "Bima", "$3" => 85_000, "$4" => "pending" },
    "sql"
  )
  rows = client.query(
    "orders.filter(status == $status).take(10)",
    { "status" => "pending" },
    "vartaql"
  )
  puts "[VartaQL Select] #{rows}"

  # 7. Update SQL
  client.query(
    "UPDATE orders SET status = $1 WHERE _id = $2",
    { "$1" => "paid", "$2" => "ord-501" },
    "sql"
  )

  # 8. Transaksi + Idempotency + Rollback
  tx = client.begin_transaction
  begin
    tx.query(
      "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
      { "$1" => "ord-502", "$2" => "Citra", "$3" => 125_000, "$4" => "paid" },
      "sql"
    )
    seq = tx.commit("ruby-cycle-ord-502")
    puts "[Txn Commit] commit_seq=#{seq}"
  rescue VartaDB::Error => e
    if e.code == "UNKNOWN_COMMIT"
      puts "[Reconciled] #{client.lookup_request_id('ruby-cycle-ord-502')}"
    else
      tx.rollback
      raise
    end
  end

  # 9. Poll CDC
  cdc = client.cdc_since(after_seq: 0, limit: 50)
  puts "[CDC] events=#{cdc['events'].size} latest_seq=#{cdc['latest_seq']}"

  # 10. Cleanup
  client.query("DELETE FROM orders WHERE _id = $1", { "$1" => "ord-501" }, "sql")
rescue VartaDB::Error => e
  warn "VartaError[#{e.code}] req=#{e.request_id}: #{e.message}"
ensure
  client.logout if client.token
end
```

---

### 4.6. C11 & C++17 (`sdks/cpp`)

- **Header:** [sdks/cpp/include/vartadb.h](../sdks/cpp/include/vartadb.h) (C11) & [sdks/cpp/include/vartadb.hpp](../sdks/cpp/include/vartadb.hpp) (C++17 RAII)
- **Prasyarat:** Compiler C11/C++17 + `libcurl` + OpenSSL.

```sh
# Build library statis & jalankan test resmi C/C++
cd sdks/cpp
make
make test
```

#### Contoh Lengkap 1 Siklus C++17 (`cycle_example.cpp`)

```cpp
#include "vartadb.hpp"
#include <cstdlib>
#include <iostream>

int main() {
    const char *pw_env = std::getenv("VARTADB_PASSWORD");
    std::string password = pw_env ? pw_env : "DevOwnerPass!2026";

    try {
        // 1. Inisialisasi TLS 1.3 + CA Pinning + Timeout 15000ms
        vartadb::Client client("https://127.0.0.1:7443", "/tmp/vartadb-dev/tls/server.crt", 15000);

        // 2. Health check
        std::cout << "[Health] " << client.health() << "\n";

        // 3. Login
        client.login("admin", password);

        // 4. Multi-database (pilih 'default' atau DB yang sudah dibuat)
        std::cout << "[Databases] " << client.list_databases() << "\n";
        client.set_database("default");

        // 5. DDL Schema (SQL)
        client.query(
            "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
            "{}", "sql");

        // 6. Insert SQL & Select VartaQL
        client.query(
            "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
            R"({"$1":"ord-601","$2":"Dian","$3":140000,"$4":"pending"})",
            "sql");

        std::string selected = client.query(
            "orders.filter(status == $status).take(10)",
            R"({"status":"pending"})",
            "vartaql");
        std::cout << "[VartaQL Select] " << selected << "\n";

        // 7. Update SQL
        client.query(
            "UPDATE orders SET status = $1 WHERE _id = $2",
            R"({"$1":"paid","$2":"ord-601"})",
            "sql");

        // 8. Transaksi RAII (otomatis rollback di destructor jika belum commit)
        {
            auto tx = client.begin_transaction();
            tx->query(
                "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                R"({"$1":"ord-602","$2":"Gita","$3":220000,"$4":"paid"})",
                "sql");
            std::string commit_json = tx->commit("cpp-cycle-ord-602");
            std::cout << "[Txn Commit] " << commit_json << "\n";
        }

        // 9. Poll CDC
        std::cout << "[CDC] " << client.cdc_since(0, 50) << "\n";

        // 10. Cleanup & Logout
        client.query("DELETE FROM orders WHERE _id = $1", R"({"$1":"ord-601"})", "sql");
        client.logout();
    } catch (const vartadb::Error &e) {
        std::cerr << "VartaError[" << e.code() << "] req=" << e.request_id() << ": " << e.message() << "\n";
        return 1;
    }
    return 0;
}
```

Compile contoh di atas:

```sh
g++ -std=c++17 -O2 -Isdks/cpp/include cycle_example.cpp sdks/cpp/libvartadb.a -lcurl -o /tmp/cycle_cpp
/tmp/cycle_cpp
```

> Untuk bahasa **C11 murni**, gunakan API pada [vartadb.h](../sdks/cpp/include/vartadb.h): `varta_client_new`, `varta_client_login`, `varta_client_query`, `varta_client_begin_txn`, `varta_client_txn_query`, `varta_client_commit_txn`, `varta_client_rollback_txn`, `varta_client_cdc_since`, `varta_client_logout`, dan selalu bebaskan memori lewat `varta_result_free(&res)` serta `varta_client_free(client)`.

---

### 4.7. Rust (`crates/varta-client`)

- **Crate:** `varta-client` + `varta-protocol` ([crates/varta-client/src/lib.rs](../crates/varta-client/src/lib.rs))

```sh
cargo test -p varta-client
```

#### Contoh Lengkap 1 Siklus (`main.rs`)

```rust
use std::collections::BTreeMap;
use std::time::Duration;
use serde_json::json;
use varta_client::VartaClient;
use varta_protocol::QueryLanguage;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ca_pem = std::fs::read("/tmp/vartadb-dev/tls/server.crt")?;
    let password = std::env::var("VARTADB_PASSWORD").unwrap_or_else(|_| "DevOwnerPass!2026".into());

    // 1. Inisialisasi TLS + CA pinning + timeout
    let mut client = VartaClient::connect_with_timeout(
        "https://127.0.0.1:7443",
        Some(&ca_pem),
        Some(Duration::from_secs(15)),
    )?;

    // 2. Health check & 3. Login
    println!("[Health] {:?}", client.health().await?);
    client.login("admin", &password).await?;

    // 4. DDL Schema (SQL)
    client.query_with_language(
        "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        BTreeMap::new(),
        QueryLanguage::Sql,
    ).await?;

    // 5. Insert SQL & Select VartaQL
    let mut ins = BTreeMap::new();
    ins.insert("$1".into(), json!("ord-701"));
    ins.insert("$2".into(), json!("Hadi"));
    ins.insert("$3".into(), json!(195_000));
    ins.insert("$4".into(), json!("pending"));
    client.query_with_language(
        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        ins,
        QueryLanguage::Sql,
    ).await?;

    let mut sel = BTreeMap::new();
    sel.insert("status".into(), json!("pending"));
    let res = client.query("orders.filter(status == $status).take(10)", sel).await?;
    println!("[VartaQL Select] {res:?}");

    // 6. Update
    let mut upd = BTreeMap::new();
    upd.insert("$1".into(), json!("paid"));
    upd.insert("$2".into(), json!("ord-701"));
    client.query_with_language("UPDATE orders SET status = $1 WHERE _id = $2", upd, QueryLanguage::Sql).await?;

    // 7. Transaksi MVCC + Rollback jika gagal
    let txn_id = client.begin_transaction().await?;
    let mut tparams = BTreeMap::new();
    tparams.insert("$1".into(), json!("ord-702"));
    tparams.insert("$2".into(), json!("Indah"));
    tparams.insert("$3".into(), json!(300_000));
    tparams.insert("$4".into(), json!("paid"));
    if let Err(e) = client.txn_query_with_language(
        &txn_id,
        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        tparams,
        QueryLanguage::Sql,
    ).await {
        let _ = client.rollback_transaction(&txn_id).await;
        return Err(e.into());
    }
    let commit_seq = client.commit_transaction(&txn_id).await?;
    println!("[Txn Commit] commit_seq={commit_seq}");

    // 8. CDC Poll & 9. Cleanup & 10. Logout
    println!("[CDC] {:?}", client.cdc(0, 50).await?);
    let mut del = BTreeMap::new();
    del.insert("$1".into(), json!("ord-701"));
    client.query_with_language("DELETE FROM orders WHERE _id = $1", del, QueryLanguage::Sql).await?;
    client.logout().await?;
    Ok(())
}
```

---

### 4.8. Python (`sdks/python`)

- **Modul:** `vartadb.client` (`VartaClient`, `VartaError`) ([sdks/python/vartadb/client.py](../sdks/python/vartadb/client.py))

```sh
PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests -v
```

#### Contoh Lengkap 1 Siklus (`cycle_example.py`)

```python
import os
from vartadb.client import VartaClient, VartaError

password = os.environ.get("VARTADB_PASSWORD", "DevOwnerPass!2026")
client = VartaClient(
    "https://127.0.0.1:7443",
    ca_cert_path="/tmp/vartadb-dev/tls/server.crt",
    timeout_seconds=15.0,
)

try:
    print("[Health]", client.health())
    client.login("admin", password)

    client.query(
        "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        language="sql",
    )
    client.query(
        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        params={"$1": "ord-801", "$2": "Joko", "$3": 110000, "$4": "pending"},
        language="sql",
    )
    res = client.query(
        "orders.filter(status == $status).take(10)",
        params={"status": "pending"},
        language="vartaql",
    )
    print("[VartaQL Select]", res)

    client.query(
        "UPDATE orders SET status = $1 WHERE _id = $2",
        params={"$1": "paid", "$2": "ord-801"},
        language="sql",
    )

    txn_id = client.begin_transaction()
    try:
        client.txn_query(
            txn_id,
            "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
            params={"$1": "ord-802", "$2": "Kartika", "$3": 205000, "$4": "paid"},
            language="sql",
        )
        seq = client.commit_transaction(txn_id, request_id="py-cycle-ord-802")
        print("[Txn Commit] commit_seq=", seq)
    except VartaError as err:
        if err.code == "UNKNOWN_COMMIT":
            print("[Reconciled]", client.lookup_request_id("py-cycle-ord-802"))
        else:
            client.rollback_transaction(txn_id)
            raise

    print("[CDC]", client.cdc_since(after_seq=0, limit=50))
    client.query("DELETE FROM orders WHERE _id = $1", params={"$1": "ord-801"}, language="sql")
finally:
    if client.token:
        client.logout()
```

---

### 4.9. TypeScript / JavaScript (`sdks/typescript`)

- **Package:** `@vartadb/sdk` ([sdks/typescript/package.json](../sdks/typescript/package.json))

```sh
npm --prefix sdks/typescript run typecheck
```

#### Contoh Lengkap 1 Siklus (`cycle_example.ts`, Node 18+)

```ts
import { VartaClient, VartaError } from "@vartadb/sdk";

// Untuk cert self-signed dev di Node.js, jalankan dengan: NODE_EXTRA_CA_CERTS=/tmp/vartadb-dev/tls/server.crt
async function main() {
  const client = new VartaClient("https://127.0.0.1:7443");
  const password = process.env.VARTADB_PASSWORD ?? "DevOwnerPass!2026";
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 15_000);

  try {
    console.log("[Health]", await client.health());
    await client.login("admin", password);

    await client.query(
      "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
      {},
      "sql",
      controller.signal
    );
    await client.query(
      "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
      { $1: "ord-901", $2: "Lestari", $3: 165000, $4: "pending" },
      "sql",
      controller.signal
    );

    const rows = await client.query(
      "orders.filter(status == $status).take(10)",
      { status: "pending" },
      "vartaql",
      controller.signal
    );
    console.log("[VartaQL Select]", rows);

    await client.query(
      "UPDATE orders SET status = $1 WHERE _id = $2",
      { $1: "paid", $2: "ord-901" },
      "sql"
    );

    const txnId = await client.beginTransaction();
    try {
      await client.txnQuery(
        txnId,
        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        { $1: "ord-902", $2: "Mega", $3: 245000, $4: "paid" },
        "sql"
      );
      const seq = await client.commitTransaction(txnId, "ts-cycle-ord-902");
      console.log("[Txn Commit] commit_seq=", seq);
    } catch (err) {
      if (err instanceof VartaError && err.code === "UNKNOWN_COMMIT") {
        console.log("[Reconciled]", await client.lookupRequestId("ts-cycle-ord-902"));
      } else {
        await client.rollbackTransaction(txnId);
        throw err;
      }
    }

    console.log("[CDC]", await client.cdcSince(0, 50));
    await client.query("DELETE FROM orders WHERE _id = $1", { $1: "ord-901" }, "sql");
  } finally {
    clearTimeout(timer);
    await client.logout().catch(() => {});
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
```

---

## Bab 5 — Panduan & Contoh Lengkap 1 Siklus: Driver Database Standar

### 5.1. JDBC Type-4 (`sdks/jdbc`)

- **Class Driver:** `io.vartadb.jdbc.VartaJdbcDriver` (terdaftar via `META-INF/services/java.sql.Driver`)
- **Format URL:** `jdbc:vartadb://host:port[/database][?caCert=...&language=sql&timeoutMs=15000&scheme=https]`
- **Fitur utama:**
  - Otomatis menerjemahkan placeholder JDBC `?` (di luar string literal `'...'`) menjadi `$1, $2, ...`.
  - Memetakan `conn.setCatalog("db")` ke header `X-Varta-Database`.
  - Memetakan `conn.setAutoCommit(false)` / `commit()` / `rollback()` ke MVCC `/v1/transactions`.

```sh
# Compile & jalankan test resmi JDBC Type-4
mkdir -p /tmp/vartadb-jdbc-test
javac -d /tmp/vartadb-jdbc-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/jdbc/src/main/java/io/vartadb/jdbc/*.java \
  sdks/jdbc/src/test/java/io/vartadb/jdbc/*.java
cp -r sdks/jdbc/src/main/resources/* /tmp/vartadb-jdbc-test/
java -cp /tmp/vartadb-jdbc-test io.vartadb.jdbc.VartaJdbcTest
```

#### Contoh Lengkap 1 Siklus (`VartaJdbcCycleExample.java`)

```java
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.Statement;
import java.util.Properties;

public final class VartaJdbcCycleExample {
    public static void main(String[] args) throws Exception {
        String url = "jdbc:vartadb://127.0.0.1:7443/ecommerce"
                + "?caCert=/tmp/vartadb-dev/tls/server.crt&language=sql&timeoutMs=15000";
        Properties props = new Properties();
        props.setProperty("user", "admin");
        props.setProperty("password", System.getenv().getOrDefault("VARTADB_PASSWORD", "DevOwnerPass!2026"));

        try (Connection conn = DriverManager.getConnection(url, props)) {
            System.out.println("[Product] " + conn.getMetaData().getDatabaseProductName());
            System.out.println("[Catalog] " + conn.getCatalog());

            try (Statement st = conn.createStatement()) {
                st.executeUpdate(
                        "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)");
            }

            // Insert terparameterisasi JDBC (?)
            try (PreparedStatement ins = conn.prepareStatement(
                    "INSERT INTO orders (_id, customer, total, status) VALUES (?, ?, ?, ?)")) {
                ins.setString(1, "ord-jdbc-1");
                ins.setString(2, "Nadia");
                ins.setLong(3, 350000L);
                ins.setString(4, "pending");
                ins.executeUpdate();
            }

            // Transaksi JDBC eksplisit
            conn.setAutoCommit(false);
            try {
                try (PreparedStatement upd = conn.prepareStatement(
                        "UPDATE orders SET status = ? WHERE _id = ?")) {
                    upd.setString(1, "paid");
                    upd.setString(2, "ord-jdbc-1");
                    upd.executeUpdate();
                }
                conn.commit();
            } catch (Exception ex) {
                conn.rollback();
                throw ex;
            } finally {
                conn.setAutoCommit(true);
            }

            // Query hasil + cek NULL
            try (PreparedStatement sel = conn.prepareStatement(
                    "SELECT _id, customer, total, status FROM orders WHERE total >= ?")) {
                sel.setLong(1, 100000L);
                try (ResultSet rs = sel.executeQuery()) {
                    while (rs.next()) {
                        long total = rs.getLong("total");
                        String totalText = rs.wasNull() ? "NULL" : Long.toString(total);
                        System.out.printf("[Row] %s | %s | %s | %s%n",
                                rs.getString("_id"), rs.getString("customer"), totalText, rs.getString("status"));
                    }
                }
            }

            // Cleanup
            try (PreparedStatement del = conn.prepareStatement("DELETE FROM orders WHERE _id = ?")) {
                del.setString(1, "ord-jdbc-1");
                del.executeUpdate();
            }
        } // close() otomatis memanggil logout
    }
}
```

---

### 5.2. Native ODBC 3.x (`sdks/odbc`)

- **Shared Library:** `sdks/odbc/libvartadb_odbc.dylib` (macOS) atau `libvartadb_odbc.so` (Linux)
- **Prasyarat:** `unixODBC` + `libcurl` + OpenSSL

```sh
# Build & jalankan test resmi ODBC 3.x
cd sdks/odbc
make
make test
```

#### Konfigurasi `odbcinst.ini` & `odbc.ini`

Lihat contoh lengkap pada [odbcinst.ini.example](../sdks/odbc/odbcinst.ini.example) dan [odbc.ini.example](../sdks/odbc/odbc.ini.example):

```ini
# ~/.odbcinst.ini
[VartaDB ODBC Driver]
Description = Native VartaDB ODBC 3.x Driver over HTTPS/TLS 1.3
Driver      = /Users/daniel/DEV/VARTADB/sdks/odbc/libvartadb_odbc.dylib
```

```ini
# ~/.odbc.ini
[VartaDB_Ecommerce]
Driver   = VartaDB ODBC Driver
Server   = https://127.0.0.1:7443
Database = ecommerce
UID      = admin
CaCert   = /tmp/vartadb-dev/tls/server.crt
Language = sql
TimeoutMs = 15000
```

#### Contoh Lengkap 1 Siklus C11 ODBC (`odbc_cycle.c`)

```c
#include <sql.h>
#include <sqlext.h>
#include <stdio.h>
#include <stdlib.h>

static void die_odbc(SQLSMALLINT htype, SQLHANDLE handle, const char *ctx) {
    SQLCHAR state[6] = {0}, msg[512] = {0};
    SQLINTEGER nat = 0;
    SQLSMALLINT len = 0;
    SQLGetDiagRec(htype, handle, 1, state, &nat, msg, sizeof(msg), &len);
    fprintf(stderr, "ODBC error (%s) [%s]: %s\n", ctx, state, msg);
    exit(1);
}

int main(void) {
    SQLHENV env = SQL_NULL_HANDLE;
    SQLHDBC dbc = SQL_NULL_HANDLE;
    SQLHSTMT stmt = SQL_NULL_HANDLE;

    if (!SQL_SUCCEEDED(SQLAllocHandle(SQL_HANDLE_ENV, SQL_NULL_HANDLE, &env))) return 1;
    SQLSetEnvAttr(env, SQL_ATTR_ODBC_VERSION, (SQLPOINTER)SQL_OV_ODBC3, 0);
    SQLAllocHandle(SQL_HANDLE_DBC, env, &dbc);

    const char *pw = getenv("VARTADB_PASSWORD");
    if (!pw) pw = "DevOwnerPass!2026";

    char conn_str[512];
    snprintf(conn_str, sizeof(conn_str),
        "Server=https://127.0.0.1:7443;Database=default;UID=admin;PWD=%s;"
        "CaCert=/tmp/vartadb-dev/tls/server.crt;Language=sql;TimeoutMs=15000;", pw);

    if (!SQL_SUCCEEDED(SQLDriverConnect(dbc, NULL, (SQLCHAR *)conn_str, SQL_NTS, NULL, 0, NULL, SQL_DRIVER_NOPROMPT))) {
        die_odbc(SQL_HANDLE_DBC, dbc, "SQLDriverConnect");
    }

    SQLAllocHandle(SQL_HANDLE_STMT, dbc, &stmt);

    // 1. DDL & Insert
    if (!SQL_SUCCEEDED(SQLExecDirect(stmt,
        (SQLCHAR *)"CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        SQL_NTS))) die_odbc(SQL_HANDLE_STMT, stmt, "DDL");

    // 2. Transaksi Manual (AUTOCOMMIT OFF -> INSERT -> COMMIT)
    SQLSetConnectAttr(dbc, SQL_ATTR_AUTOCOMMIT, (SQLPOINTER)SQL_AUTOCOMMIT_OFF, 0);
    if (!SQL_SUCCEEDED(SQLExecDirect(stmt,
        (SQLCHAR *)"INSERT INTO orders (_id, customer, total, status) VALUES ('ord-odbc-1', 'Oki', 510000, 'paid')",
        SQL_NTS))) {
        SQLEndTran(SQL_HANDLE_DBC, dbc, SQL_ROLLBACK);
        die_odbc(SQL_HANDLE_STMT, stmt, "INSERT");
    }
    if (!SQL_SUCCEEDED(SQLEndTran(SQL_HANDLE_DBC, dbc, SQL_COMMIT))) {
        die_odbc(SQL_HANDLE_DBC, dbc, "COMMIT");
    }
    SQLSetConnectAttr(dbc, SQL_ATTR_AUTOCOMMIT, (SQLPOINTER)SQL_AUTOCOMMIT_ON, 0);

    // 3. SELECT & Fetch
    if (!SQL_SUCCEEDED(SQLExecDirect(stmt,
        (SQLCHAR *)"SELECT _id, total FROM orders WHERE _id = 'ord-odbc-1'", SQL_NTS))) {
        die_odbc(SQL_HANDLE_STMT, stmt, "SELECT");
    }
    while (SQLFetch(stmt) == SQL_SUCCESS) {
        char id[64] = {0};
        SQLINTEGER total = 0;
        SQLLEN ind_id = 0, ind_total = 0;
        SQLGetData(stmt, 1, SQL_C_CHAR, id, sizeof(id), &ind_id);
        SQLGetData(stmt, 2, SQL_C_SLONG, &total, sizeof(total), &ind_total);
        printf("[ODBC Row] _id=%s total=%s\n", id, ind_total == SQL_NULL_DATA ? "NULL" : "ok");
    }
    SQLCloseCursor(stmt);

    // 4. Cleanup & Disconnect
    SQLExecDirect(stmt, (SQLCHAR *)"DELETE FROM orders WHERE _id = 'ord-odbc-1'", SQL_NTS);
    SQLFreeHandle(SQL_HANDLE_STMT, stmt);
    SQLDisconnect(dbc);
    SQLFreeHandle(SQL_HANDLE_DBC, dbc);
    SQLFreeHandle(SQL_HANDLE_ENV, env);
    return 0;
}
```

---

## Bab 6 — Panduan & Contoh Lengkap 1 Siklus: BI Connectors

### 6.1. Microsoft Power BI (`connectors/powerbi`)

Power BI Desktop mendukung dua jalur koneksi ke VartaDB (`/v1` HTTPS/TLS 1.3):

#### Opsi A: Power Query M Custom Connector ([VartaDB.pq](../connectors/powerbi/VartaDB.pq))

1. **Build ekstensi `.mez`:**
   - Buka folder `connectors/powerbi/` di Power Query SDK (VS Code *Power Query SDK* atau Visual Studio).
   - Build project menghasilkan `VartaDB.mez`.
   - Salin `VartaDB.mez` ke `%USERPROFILE%\Documents\Power BI Desktop\Custom Connectors\`.
   - Di Power BI Desktop: **File → Options → Security → Data Extensions**, pilih opsi izin ekstensi terverifikasi (atau mode dev lokal bila memakai sertifikat dev).
2. **Siklus 1 Kali di Power BI Desktop:**
   - Klik **Get Data → Other → VartaDB**, masukkan `serverUrl` (`https://127.0.0.1:7443`) dan `database` (`ecommerce`).
   - Saat diminta kredensial, pilih **Basic (`UsernamePassword`)**, isi `admin` + password. Konektor otomatis memanggil `POST /v1/auth/login` dan menolak `http://` non-loopback.
   - Jelajahi tabel dari Navigation Table (`GET /v1/catalog`), atau jalankan custom query di **Power Query Editor** sesuai [VartaDB.query.pq](../connectors/powerbi/VartaDB.query.pq):

```powerquery
let
    // 1. Jelajahi seluruh koleksi pada database 'ecommerce'
    Catalog = VartaDB.Contents("https://127.0.0.1:7443", "ecommerce"),
    // 2. Atau jalankan SQL S1/S2 langsung dengan batas baris aman
    OrdersSql = VartaDB.Query(
        "https://127.0.0.1:7443",
        "SELECT _id, customer, total, status FROM orders WHERE status = 'paid' LIMIT 500",
        "sql",
        "ecommerce"
    ),
    // 3. Atau jalankan VartaQL native
    OrdersVql = VartaDB.Query(
        "https://127.0.0.1:7443",
        "orders.take(500)",
        "vartaql",
        "ecommerce"
    )
in
    OrdersSql
```

   - Klik **Close & Apply**, buat visualisasi dashboard, lalu tekan **Refresh** kapan saja untuk menarik snapshot terbaru.

#### Opsi B: Jalur Cepat via ODBC DSN

Jika belum memasang `.mez`, daftarkan DSN menggunakan driver native `sdks/odbc`, lalu di Power BI pilih **Get Data → Other → ODBC → VartaDB_Ecommerce**.

---

### 6.2. Tableau (`connectors/tableau`)

Konektor Tableau (`vartadb_jdbc`) menghubungkan Tableau Desktop / Server ke VartaDB menggunakan driver **JDBC Type-4** ([sdks/jdbc/](../sdks/jdbc/README.md)) dengan metadata pada [manifest.xml](../connectors/tableau/manifest.xml) dan [dialect.tdd](../connectors/tableau/dialect.tdd).

#### Langkah Instalasi & 1 Siklus Penggunaan

1. **Bangun & pasang driver JDBC VartaDB ke folder `Drivers` Tableau:**
   ```sh
   mkdir -p /tmp/vartadb-jdbc-dist ~/Library/Tableau/Drivers
   javac -d /tmp/vartadb-jdbc-dist \
     sdks/java/src/main/java/io/vartadb/client/*.java \
     sdks/jdbc/src/main/java/io/vartadb/jdbc/*.java
   cp -r sdks/jdbc/src/main/resources/* /tmp/vartadb-jdbc-dist/
   jar cf ~/Library/Tableau/Drivers/vartadb-jdbc-0.1.0-alpha.jar -C /tmp/vartadb-jdbc-dist .
   ```
   *(Di Windows salin ke `C:\Program Files\Tableau\Drivers\`; di Linux ke `/opt/tableau/tableau_driver/jdbc/`).*
2. **Muat plugin konektor Tableau:**
   - Gunakan Tableau Connector SDK (`taco pack` pada folder [connectors/tableau/](../connectors/tableau/)) **atau** jalankan Tableau Desktop dari terminal dev dengan flag:
     ```sh
     /Applications/Tableau\ Desktop*.app/Contents/MacOS/Tableau -DConnectPluginsPath=/Users/daniel/DEV/VARTADB/connectors/tableau
     ```
3. **Koneksi & Visualisasi (1 Siklus):**
   - Pada menu **Connect → To a Server → VartaDB (JDBC)**, isi:
     - **Server:** `127.0.0.1` (atau domain produksi TLS)
     - **Port:** `7443`
     - **Database:** `ecommerce`
     - **Username / Password:** `admin` / password Anda
     - **CA Certificate:** `/tmp/vartadb-dev/tls/server.crt`
   - Drag tabel `orders` ke kanvas **Data Source**, atau klik **New Custom SQL** (`SELECT _id, customer, total, status FROM orders`).
   - Buka **Sheet 1**, buat chart/tabel agregasi, dan tekan **Refresh** (atau jadwalkan Extract Refresh di Tableau Server).

Alternatif tanpa `.taco`: pilih **Other Databases (ODBC)** di Tableau memakai DSN dari `sdks/odbc`.

---

## Bab 7 — Panduan & Contoh Lengkap 1 Siklus: Streaming & Orchestration

### 7.1. Apache Kafka Connect (`connectors/kafka`)

Menyediakan **CDC Source** (`VartaCdcSourceEngine`) yang membaca `/v1/cdc` berurutan (`after_seq`) dan **Idempotent Sink** (`VartaSinkWriter`) yang menulis batch ke VartaDB dalam transaksi MVCC dengan lookup `GET /v1/idempotency/{request_id}`.

```sh
# Compile & jalankan test resmi Kafka Connector
mkdir -p /tmp/vartadb-kafka-test
javac -d /tmp/vartadb-kafka-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/kafka/src/main/java/io/vartadb/kafka/*.java \
  connectors/kafka/src/test/java/io/vartadb/kafka/*.java
java -cp /tmp/vartadb-kafka-test io.vartadb.kafka.VartaKafkaConnectorTest
```

#### Contoh Lengkap 1 Siklus (`KafkaCycleExample.java`)

```java
import io.vartadb.kafka.VartaCdcSourceEngine;
import io.vartadb.kafka.VartaKafkaConfig;
import io.vartadb.kafka.VartaSinkWriter;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import java.util.Map;

public final class KafkaCycleExample {
    public static void main(String[] args) {
        String password = System.getenv().getOrDefault("VARTADB_PASSWORD", "DevOwnerPass!2026");

        // 1. Konfigurasi TLS 1.3 + topic prefix + batch limit
        VartaKafkaConfig cfg = new VartaKafkaConfig(
                "https://127.0.0.1:7443",
                "ecommerce",
                "admin",
                password,
                Path.of("/tmp/vartadb-dev/tls/server.crt"),
                "varta",
                0L,
                100,
                Duration.ofSeconds(15));

        // 2. Sink: tulis batch dokumen secara atomik & idempotent (aman di-retry Kafka Connect)
        try (VartaSinkWriter sink = new VartaSinkWriter(cfg)) {
            List<Map<String, Object>> batch = List.of(
                    Map.of("_id", "kfk-101", "customer", "Putra", "total", 120000, "status", "paid"),
                    Map.of("_id", "kfk-102", "customer", "Qori", "total", 230000, "status", "paid"));
            long seq = sink.upsertBatch("orders", batch, "kafka-partition0-offset-100");
            System.out.println("[Kafka Sink] committed commit_seq=" + seq);
        }

        // 3. CDC Source: poll event commit terbaru dari seq=0 ke topik 'varta.<collection>'
        try (VartaCdcSourceEngine source = new VartaCdcSourceEngine(cfg)) {
            List<VartaCdcSourceEngine.CdcRecord> records = source.poll();
            for (var rec : records) {
                System.out.printf("[Kafka CDC] topic=%s key=%s seq=%d op=%s%n",
                        rec.topic(), rec.key(), rec.offsetSeq(), rec.envelope().get("op"));
            }
            System.out.println("[Kafka Offset] nextAfterSeq=" + source.currentOffsetSeq());
        }
    }
}
```

---

### 7.2. Apache Flink (`connectors/flink`)

Menyediakan **Checkpointable CDC Source** (`VartaFlinkCdcSource`) dengan `snapshotState()` / `restoreState()` dan **Checkpoint-Aligned Idempotent Sink** (`VartaFlinkTransactionalSink`) yang menghasilkan `request_id = "flink-<jobTaskId>-ckpt-<checkpointId>"`.

```sh
# Compile & jalankan test resmi Flink Connector
mkdir -p /tmp/vartadb-flink-test
javac -d /tmp/vartadb-flink-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/flink/src/main/java/io/vartadb/flink/*.java \
  connectors/flink/src/test/java/io/vartadb/flink/*.java
java -cp /tmp/vartadb-flink-test io.vartadb.flink.VartaFlinkConnectorTest
```

#### Contoh Lengkap 1 Siklus (`FlinkCycleExample.java`)

```java
import io.vartadb.flink.VartaFlinkCdcSource;
import io.vartadb.flink.VartaFlinkTransactionalSink;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import java.util.Map;

public final class FlinkCycleExample {
    public static void main(String[] args) {
        String url = "https://127.0.0.1:7443";
        Path caCert = Path.of("/tmp/vartadb-dev/tls/server.crt");
        String password = System.getenv().getOrDefault("VARTADB_PASSWORD", "DevOwnerPass!2026");

        // 1. Flink Sink terikat ke checkpoint ID (aman terhadap restart subtask)
        try (VartaFlinkTransactionalSink sink = new VartaFlinkTransactionalSink(
                url, "ecommerce", "admin", password, caCert, "orders-writer-0", Duration.ofSeconds(15))) {
            long seq = sink.commitCheckpointBatch(
                    42L,
                    "orders",
                    List.of(Map.of("_id", "flk-42", "customer", "Rama", "total", 540000, "status", "paid")));
            System.out.println("[Flink Sink] checkpoint=42 commit_seq=" + seq);
        }

        // 2. Flink CDC Source dengan restore & snapshot offset state
        try (VartaFlinkCdcSource source = new VartaFlinkCdcSource(
                url, "ecommerce", "admin", password, caCert, 0L, 100, Duration.ofSeconds(15))) {
            source.restoreState(0L);
            List<Map<String, Object>> events = source.pollNextBatch();
            long checkpointSeq = source.snapshotState();
            System.out.printf("[Flink Source] fetched=%d snapshotState=%d%n", events.size(), checkpointSeq);
        }
    }
}
```

---

### 7.3. Apache Airflow (`connectors/airflow`)

Provider resmi Airflow (`vartadb_provider`) membungkus Python SDK (`sdks/python`) lewat `VartaDBHook`, `VartaDBQueryOperator`, dan `VartaDBCdcSensor`.

```sh
# Jalankan unit test resmi Airflow Provider
PYTHONPATH=sdks/python:connectors/airflow \
  python3 -m unittest discover -s connectors/airflow/tests -v
```

#### Langkah 1: Daftarkan Connection di Airflow CLI

```sh
airflow connections add vartadb_default \
  --conn-type vartadb \
  --conn-host 127.0.0.1 \
  --conn-port 7443 \
  --conn-login admin \
  --conn-password 'DevOwnerPass!2026' \
  --conn-extra '{"scheme":"https","ca_cert_path":"/tmp/vartadb-dev/tls/server.crt","timeout_seconds":15}'
```

#### Langkah 2: Contoh DAG Lengkap 1 Siklus (`dags/vartadb_orders_etl.py`)

```python
from datetime import datetime
from airflow import DAG
from airflow.decorators import task
from vartadb_provider.hooks.vartadb import VartaDBHook
from vartadb_provider.operators.vartadb import VartaDBQueryOperator
from vartadb_provider.sensors.vartadb import VartaDBCdcSensor

with DAG(
    dag_id="vartadb_orders_1_cycle",
    start_date=datetime(2026, 1, 1),
    schedule="@hourly",
    catchup=False,
) as dag:
    # 1. Pastikan schema tersedia
    ensure_schema = VartaDBQueryOperator(
        task_id="ensure_schema",
        vartadb_conn_id="vartadb_default",
        statement="CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        language="sql",
    )

    # 2. Sisipkan record harian terparameterisasi
    insert_order = VartaDBQueryOperator(
        task_id="insert_order",
        vartadb_conn_id="vartadb_default",
        statement="INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        params={"$1": "ord-af-{{ ds_nodash }}", "$2": "Sinta", "$3": 290000, "$4": "paid"},
        language="sql",
    )

    # 3. Tunggu event CDC masuk
    wait_cdc = VartaDBCdcSensor(
        task_id="wait_cdc_event",
        vartadb_conn_id="vartadb_default",
        after_seq=0,
        poke_interval=10,
        timeout=120,
    )

    # 4. Agregasi ringkas memakai VartaDBHook lalu tutup sesi
    @task
    def summarize_orders() -> dict:
        hook = VartaDBHook(vartadb_conn_id="vartadb_default")
        try:
            return hook.run_query(
                "SELECT status, COUNT(*) AS jumlah FROM orders GROUP BY status",
                language="sql",
            )
        finally:
            hook.close()

    ensure_schema >> insert_order >> wait_cdc >> summarize_orders()
```

---

## Bab 8 — Penanganan Error (`ErrorCode`), Keamanan Produksi & Troubleshooting

### 8.1. Tabel Kode Error `/v1` & Tindakan yang Benar

| Kode Error | Arti | Tindakan yang Direkomendasikan |
|---|---|---|
| `UNAUTHENTICATED` | Token kosong, kedaluwarsa, atau kredensial salah | Lakukan `login` ulang. Jangan pernah mem-bypass atau me-log password. |
| `FORBIDDEN` / `08001` | Akses ditolak oleh RBAC, atau mencoba `http://` pada host non-loopback | Gunakan `https://` + TLS 1.3; periksa role akun (`admin`/`writer`/`reader`) serta izin database. |
| `INVALID_QUERY` | Kesalahan sintaks SQL/VartaQL, bahasa bukan `"sql"`/`"vartaql"`, atau parameter tidak cocok | Perbaiki query atau tipe parameter; selalu pakai bound params (`$1` / `$param`). |
| `NOT_FOUND` | Koleksi, database, atau transaksi ID tidak ditemukan | Verifikasi nama database (`X-Varta-Database`) dan koleksi lewat `/v1/catalog` atau `/v1/databases`. |
| `CONFLICT` | Konflik transaksi MVCC (write-write conflict) atau resource sudah ada | Untuk create database/idempotency boleh diabaikan; untuk konflik transaksi lakukan `rollback` lalu ulangi transaksi dengan data terbaru. |
| `DEADLINE_EXCEEDED` | Request melewati batas timeout client/server atau dibatalkan | Naikkan timeout pada operasi batch besar, batasi `LIMIT`/paginasi, dan cek beban server. |
| `UNKNOWN_COMMIT` | Koneksi terputus saat `commit` sedang berjalan; **hasil belum pasti** | **DILARANG mengulang transaksi secara membabi-buta!** Panggil `GET /v1/idempotency/{request_id}` (`lookupRequestId`) untuk rekonsiliasi apakah commit sudah masuk atau belum. |
| `UNSUPPORTED_FEATURE` | Klausa SQL/VartaQL atau fitur belum diimplementasikan di engine saat ini | Lihat daftar kemampuan aktual di [FEATURES_AND_SPECIFICATIONS.md](FEATURES_AND_SPECIFICATIONS.md) dan [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md). |
| `STORAGE_ERROR` | Gangguan transport/TLS/I/O atau validasi sertifikat CA gagal | Periksa path `server.crt`, SAN host sertifikat, firewall port `7443`, dan status server `/v1/health`. |

### 8.2. Checklist Keamanan Produksi Connector

1. **Wajib HTTPS / TLS 1.3** — Gunakan CA internal/publik terpercaya; non-loopback `http://` ditolak di level client maupun driver (`08001`).
2. **Least Privilege & Isolasi Database** — Jangan berikan akun `owner`/`admin` ke aplikasi harian atau dashboard BI; pisahkan user `reader` untuk Power BI/Tableau/Airflow sensor.
3. **Selalu Gunakan Parameter Binding** — Gunakan `$1, $2` (SQL), `$name` (VartaQL), atau `?` (JDBC) untuk mencegah injeksi query.
4. **Batasi Ukuran Hasil (`LIMIT` / `take`)** — Selalu pasang batas baris wajar pada aplikasi BI, editor, maupun API backend.
5. **Idempotency pada Operasi Kritis & Sink** — Selalu sertakan `request_id` unik saat memanggil `commit` dan lakukan rekonsiliasi lewat `/v1/idempotency/{request_id}` bila terjadi timeout saat commit.

### 8.3. Troubleshooting Cepat

- **Error sertifikat TLS (`TLS error` / `PKIX path building failed` / `SSLHandshakeException`):**
  Pastikan `server.crt` menyertakan Subject Alternative Name (SAN) sesuai hostname/IP (`DNS:localhost,IP:127.0.0.1` atau domain server Anda) dan path `caCertPath` terbaca oleh proses aplikasi.
- **Query selalu membaca database `default` padahal sudah membuat database baru:**
  Pastikan `setDatabase("nama_db")` (Go/Java/PHP/.NET/Ruby/C++), `setCatalog("nama_db")` (JDBC), atau parameter `Database=nama_db` (ODBC/Power BI/Tableau) dipanggil sebelum query dijalankan.
- **ODBC tidak menemukan driver di macOS/Linux:**
  Cek `odbcinst -j` untuk memastikan path `~/.odbcinst.ini` dan `~/.odbc.ini` menunjuk ke `libvartadb_odbc.dylib` (macOS) atau `libvartadb_odbc.so` (Linux).
