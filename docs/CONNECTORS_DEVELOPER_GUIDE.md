# VartaDB Connectors Developer Guide & User Manual

> **Language / Bahasa:** **English** | [Bahasa Indonesia](CONNECTORS_DEVELOPER_GUIDE.id.md)

This document is a comprehensive end-to-end developer guide and user manual for all language SDKs, standard database drivers (**JDBC** & **ODBC**), **Business Intelligence** connectors (**Power BI** & **Tableau**), and **Streaming & Orchestration** connectors (**Apache Kafka**, **Apache Flink**, & **Apache Airflow**) in **VartaDB**.

> **Engine Status & Feature Scope:** All connectors communicate exclusively with the official VartaDB `/v1` HTTP JSON API over **TLS 1.3** (`SEC-01`). No connector ever accesses WAL directories, raw data files, or encryption keys directly. Features marked `PLANNED` in [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md) are not claimed as available; for CLI administration, server setup, and a general VartaQL/SQL overview, see [tutorial.md](tutorial.md).

---

## Table of Contents

- [Chapter 1 — Architecture Overview & Connector Matrix](#chapter-1--architecture-overview--connector-matrix)
- [Chapter 2 — Prerequisites & Running VartaDB Server (TLS 1.3)](#chapter-2--prerequisites--running-vartadb-server-tls-13)
- [Chapter 3 — Standard End-to-End 1-Cycle Scenario](#chapter-3--standard-end-to-end-1-cycle-scenario)
- [Chapter 4 — Complete 1-Cycle Guides: Language SDKs](#chapter-4--complete-1-cycle-guides-language-sdks)
  - [4.1 Go (`sdks/go`)](#41-go-sdksgo)
  - [4.2 Java (`sdks/java`)](#42-java-sdksjava)
  - [4.3 PHP (`sdks/php`)](#43-php-sdksphp)
  - [4.4 C# / .NET 8 & ADO.NET (`sdks/dotnet`)](#44-c--net-8--adonet-sdksdotnet)
  - [4.5 Ruby (`sdks/ruby`)](#45-ruby-sdksruby)
  - [4.6 C11 & C++17 (`sdks/cpp`)](#46-c11--c17-sdkscpp)
  - [4.7 Rust (`crates/varta-client`)](#47-rust-cratesvarta-client)
  - [4.8 Python (`sdks/python`)](#48-python-sdkspython)
  - [4.9 TypeScript / JavaScript (`sdks/typescript`)](#49-typescript--javascript-sdkstypescript)
- [Chapter 5 — Complete 1-Cycle Guides: Standard Database Drivers](#chapter-5--complete-1-cycle-guides-standard-database-drivers)
  - [5.1 JDBC Type-4 (`sdks/jdbc`)](#51-jdbc-type-4-sdksjdbc)
  - [5.2 Native ODBC 3.x (`sdks/odbc`)](#52-native-odbc-3x-sdksodbc)
- [Chapter 6 — Complete 1-Cycle Guides: BI Connectors](#chapter-6--complete-1-cycle-guides-bi-connectors)
  - [6.1 Microsoft Power BI (`connectors/powerbi`)](#61-microsoft-power-bi-connectorspowerbi)
  - [6.2 Tableau (`connectors/tableau`)](#62-tableau-connectorstableau)
- [Chapter 7 — Complete 1-Cycle Guides: Streaming & Orchestration](#chapter-7--complete-1-cycle-guides-streaming--orchestration)
  - [7.1 Apache Kafka Connect (`connectors/kafka`)](#71-apache-kafka-connect-connectorskafka)
  - [7.2 Apache Flink (`connectors/flink`)](#72-apache-flink-connectorsflink)
  - [7.3 Apache Airflow (`connectors/airflow`)](#73-apache-airflow-connectorsairflow)
- [Chapter 8 — Error Handling (`ErrorCode`), Production Security & Troubleshooting](#chapter-8--error-handling-errorcode-production-security--troubleshooting)

---

## Chapter 1 — Architecture Overview & Connector Matrix

Every VartaDB connector uses the same uniform `/v1` HTTP JSON contract over HTTPS/TLS 1.3:

```text
  Applications / BI / Pipelines (Go, Java, PHP, .NET, Ruby, C/C++, Python, TS, Rust, JDBC, ODBC, Power BI, Tableau, Kafka, Flink, Airflow)
        │
        │  HTTPS / TLS 1.3 (Bearer Token + X-Varta-Database Header)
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

### Complete Connector Matrix

| Category | Connector | Repo Path | Runtime / Dependencies | Multi-DB (`X-Varta-Database`) | Query Dialects | Verified Test Command |
|---|---|---|---|---|---|---|
| Language SDK | **Rust** | [crates/varta-client](../crates/varta-client) | Rust 1.100+, `reqwest` + `rustls` | Server default | `vartaql`, `sql` | `cargo test -p varta-client` |
| Language SDK | **Python** | [sdks/python](../sdks/python) | Python 3.9+ (stdlib `urllib`, `ssl`) | Server default (`_request` extensible) | `vartaql`, `sql` | `PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests` |
| Language SDK | **TypeScript / JS** | [sdks/typescript](../sdks/typescript) | Node 18+ / Browser (`fetch`) | Server default | `vartaql`, `sql` | `npm --prefix sdks/typescript run typecheck` |
| Language SDK | **Go** | [sdks/go](../sdks/go) | Go 1.21+ (stdlib `net/http`, `crypto/tls`) | Yes (`WithDatabase` / `SetDatabase` + DB CRUD) | `vartaql`, `sql` | `cd sdks/go && go test -v ./...` |
| Language SDK | **Java** | [sdks/java](../sdks/java) | Java 17+ (`java.net.http.HttpClient`) | Yes (`setDatabase` + DB CRUD) | `vartaql`, `sql` | `javac` + `java io.vartadb.client.VartaClientTest` |
| Language SDK | **PHP** | [sdks/php](../sdks/php) | PHP 8.1+ + `ext-curl`, `ext-json` | Yes (`setDatabase` + DB CRUD) | `vartaql`, `sql` | `php sdks/php/tests/run_tests.php` |
| Language SDK | **C# / .NET 8 + ADO.NET** | [sdks/dotnet](../sdks/dotnet) | .NET 8 SDK (`HttpClient`, `DbConnection`) | Yes (`SetDatabase` / `ChangeDatabase` + DB CRUD) | `vartaql`, `sql` | `dotnet test sdks/dotnet/VartaDB.Client.Tests/VartaDB.Client.Tests.csproj` |
| Language SDK | **Ruby** | [sdks/ruby](../sdks/ruby) | Ruby 2.6+ / 3.x (stdlib `net/http`, `openssl`) | Yes (`database=` + DB CRUD) | `vartaql`, `sql` | `ruby sdks/ruby/test/test_client.rb` |
| Language SDK | **C11 & C++17** | [sdks/cpp](../sdks/cpp) | C11 / C++17 + `libcurl` + OpenSSL | Yes (`set_database` + `list_databases`) | `vartaql`, `sql` | `cd sdks/cpp && make test` |
| DB Driver | **JDBC Type-4** | [sdks/jdbc](../sdks/jdbc) | Java 17+ + `sdks/java` | Yes (`jdbc:vartadb://.../db` & `setCatalog`) | `sql` (default), `vartaql` | `javac` + `java io.vartadb.jdbc.VartaJdbcTest` |
| DB Driver | **ODBC 3.x Native** | [sdks/odbc](../sdks/odbc) | C11 + `unixODBC` + `libcurl` | Yes (`Database=...` in DSN / conn string) | `sql` (default), `vartaql` | `cd sdks/odbc && make test` |
| BI Tool | **Microsoft Power BI** | [connectors/powerbi](../connectors/powerbi) | Power Query SDK (`.mez`) or ODBC | Yes (`VartaDB.Contents(url, db)`) | `sql`, `vartaql` | Structure validation + `VartaDB.query.pq` |
| BI Tool | **Tableau** | [connectors/tableau](../connectors/tableau) | Tableau Connector SDK + `sdks/jdbc` / ODBC | Yes (`connectionFields.xml` + JDBC catalog) | `sql` | XML validation (`dialect.tdd`, `manifest.xml`) |
| Streaming | **Apache Kafka** | [connectors/kafka](../connectors/kafka) | Java 17+ + `sdks/java` | Yes (`VartaKafkaConfig.database`) | `vartaql` + CDC | `javac` + `java io.vartadb.kafka.VartaKafkaConnectorTest` |
| Streaming | **Apache Flink** | [connectors/flink](../connectors/flink) | Java 17+ + `sdks/java` | Yes (`database` parameter) | `vartaql` + CDC | `javac` + `java io.vartadb.flink.VartaFlinkConnectorTest` |
| Orchestration | **Apache Airflow** | [connectors/airflow](../connectors/airflow) | Python 3.9+ + `sdks/python` | Connection target (`VartaDBHook`) | `sql`, `vartaql` + CDC | `PYTHONPATH=sdks/python:connectors/airflow python3 -m unittest discover -s connectors/airflow/tests -v` |

> **CI Verification:** All connectors above are integrated into [ci.yml](../.github/workflows/ci.yml) (`phase-2.5-validation` branch, commit `a3d1efb`, GitHub Actions Run `#48492249801` completed `4/4 success` across Ubuntu, macOS, and Windows).

---

## Chapter 2 — Prerequisites & Running VartaDB Server (TLS 1.3)

Before running the 1-cycle examples in subsequent chapters, start a local TLS-1.3-enabled VartaDB instance.

### 2.1. Build the Release Binary

```sh
cargo build --workspace --release
```

### 2.2. Initialize Storage, Master Key, Owner Password & TLS Certificate

```sh
mkdir -p /tmp/vartadb-dev/{data,tls,backups}

# 1. Initialize XChaCha20-Poly1305 encrypted storage
./target/release/vartadb init \
  --data-dir /tmp/vartadb-dev/data \
  --key-file /tmp/vartadb-dev/master.key

# 2. Create protected owner password file (0600 permissions; never pass secrets via CLI args)
printf 'DevOwnerPass!2026\n' > /tmp/vartadb-dev/owner.pw
chmod 600 /tmp/vartadb-dev/owner.pw

# 3. Generate local TLS certificate with SANs for 127.0.0.1 & localhost
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout /tmp/vartadb-dev/tls/server.key \
  -out /tmp/vartadb-dev/tls/server.crt \
  -days 30 \
  -subj "/CN=127.0.0.1" \
  -addext "subjectAltName=DNS:localhost,IP:127.0.0.1"
```

### 2.3. Start VartaDB Server & Verify Health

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

Verify in another terminal:

```sh
curl --cacert /tmp/vartadb-dev/tls/server.crt https://127.0.0.1:7443/v1/health
# Expected output: {"status":"ok","version":"0.1.0-alpha"}
```

> **Security Warning (`SEC-01`):**
> - Every SDK and driver rejects plaintext `http://` for non-loopback hosts with error code `08001` / `FORBIDDEN`.
> - Always use `https://` with CA certificate pinning (`server.crt` or your production CA) for remote connections.
> - Never hardcode passwords, bearer tokens, or `master.key` paths into source control or application logs.

---

## Chapter 3 — Standard End-to-End 1-Cycle Scenario

For consistency and easy comparison, every code example in Chapters 4, 5, and 7 demonstrates one complete **10-step lifecycle**:

1. **Client Initialization & TLS:** Configure `https://127.0.0.1:7443`, `caCertPath = /tmp/vartadb-dev/tls/server.crt`, and a `15s` request timeout.
2. **Health & Capabilities Check:** Confirm server readiness (`GET /v1/health` / `capabilities`).
3. **Authentication Login:** `POST /v1/auth/login` to obtain a scoped bearer session token.
4. **Multi-Database Routing:** Create/select a logical database (e.g., `ecommerce`) via `X-Varta-Database` (where supported by the SDK/driver).
5. **Schema / DDL (SQL):** Create the `orders` table/collection (`CREATE TABLE IF NOT EXISTS orders ...`).
6. **Insert & Parameterized Query (SQL & VartaQL):** Insert records and read them back using bound parameters (`$1`, `$status`) — never string concatenation.
7. **Targeted Update & Delete:** Update status and remove test records with explicit `WHERE` clauses.
8. **MVCC Transaction + Idempotency + Rollback:** Begin a transaction (`begin`), insert data, commit with an idempotent `request_id`, plus an explicit `rollback` path on failure and `UNKNOWN_COMMIT` reconciliation.
9. **Change Data Capture (CDC):** Poll committed changes via `/v1/cdc?after_seq=0&limit=50`.
10. **Error Handling & Logout/Close:** Handle structured `VartaError` (`code`, `message`, `request_id`) and cleanly revoke the session (`POST /v1/auth/logout`).

> **VartaQL vs. SQL Syntax Notes:**
> - **SQL (`"sql"`):** Supports positional `$1, $2` placeholders (or JDBC `?`) for `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE TABLE`, `JOIN`, and `GROUP BY`.
> - **VartaQL (`"vartaql"`):** Pythonic collection expressions such as `orders.insert($doc)` or `orders.filter(status == $status).take(10)`.

---

## Chapter 4 — Complete 1-Cycle Guides: Language SDKs

### 4.1. Go (`sdks/go`)

- **Module path:** `module github.com/vartadb/VartaDB/sdks/go` ([sdks/go/go.mod](../sdks/go/go.mod))
- **Prerequisites:** Go 1.21+ (zero external dependencies).

```sh
# Run official Go SDK unit tests
cd sdks/go && go test -v ./...
```

#### Complete 1-Cycle Example (`main.go`)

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

	// 1. Initialize TLS 1.3 client with CA pinning and timeout
	client, err := vartadb.NewClient(
		"https://127.0.0.1:7443",
		vartadb.WithCACertFile(caPath),
		vartadb.WithTimeout(15*time.Second),
	)
	if err != nil {
		log.Fatalf("client init failed: %v", err)
	}

	// 2. Health check
	health, err := client.Health(ctx)
	if err != nil {
		log.Fatalf("health check failed: %v", err)
	}
	fmt.Printf("[Health] status=%s version=%s\n", health.Status, health.Version)

	// 3. Login
	loginResp, err := client.Login(ctx, "admin", password)
	if err != nil {
		log.Fatalf("login failed: %v", err)
	}
	fmt.Printf("[Login] user=%s\n", loginResp.Username)
	defer func() {
		_ = client.Logout(context.Background())
	}()

	// 4. Multi-database: create & select 'ecommerce'
	if _, err := client.CreateDatabase(ctx, "ecommerce"); err != nil {
		var verr *vartadb.VartaError
		if !(errors.As(err, &verr) && verr.Code == "CONFLICT") {
			log.Fatalf("create database failed: %v", err)
		}
	}
	client.SetDatabase("ecommerce")

	// 5. DDL Schema (SQL)
	if _, err := client.Query(ctx,
		`CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)`,
		nil, vartadb.LanguageSQL); err != nil {
		log.Fatalf("DDL failed: %v", err)
	}

	// 6a. Parameterized Insert (SQL)
	if _, err := client.Query(ctx,
		`INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)`,
		map[string]any{"$1": "ord-101", "$2": "Alice", "$3": 250000, "$4": "pending"},
		vartadb.LanguageSQL); err != nil {
		log.Fatalf("SQL insert failed: %v", err)
	}

	// 6b. Parameterized Select (VartaQL)
	vqlRes, err := client.Query(ctx,
		`orders.filter(status == $status).take(10)`,
		map[string]any{"status": "pending"},
		vartadb.LanguageVartaQL)
	if err != nil {
		log.Fatalf("VartaQL select failed: %v", err)
	}
	fmt.Printf("[VartaQL Select] total_rows=%d rows=%v\n", vqlRes.TotalRows, vqlRes.Rows)

	// 7. Parameterized Update (SQL)
	upd, err := client.Query(ctx,
		`UPDATE orders SET status = $1 WHERE _id = $2`,
		map[string]any{"$1": "paid", "$2": "ord-101"},
		vartadb.LanguageSQL)
	if err != nil {
		log.Fatalf("update failed: %v", err)
	}
	fmt.Printf("[Update] affected=%d\n", upd.Affected)

	// 8. MVCC Transaction + Idempotency Request ID + Rollback Safety
	tx, err := client.BeginTransaction(ctx)
	if err != nil {
		log.Fatalf("begin tx failed: %v", err)
	}
	if _, err := tx.Query(ctx,
		`INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)`,
		map[string]any{"$1": "ord-102", "$2": "Bob", "$3": 420000, "$4": "paid"},
		vartadb.LanguageSQL); err != nil {
		_ = tx.Rollback(ctx)
		log.Fatalf("tx query failed (rolled back): %v", err)
	}
	commitSeq, err := tx.Commit(ctx, "go-cycle-ord-102")
	if err != nil {
		var verr *vartadb.VartaError
		if errors.As(err, &verr) && verr.Code == "UNKNOWN_COMMIT" {
			if existing, lerr := client.LookupRequestID(ctx, "go-cycle-ord-102"); lerr == nil && existing != nil {
				commitSeq = *existing
			}
		} else {
			log.Fatalf("commit failed: %v", err)
		}
	}
	fmt.Printf("[Txn Commit] commit_seq=%d\n", commitSeq)

	// 9. Poll CDC Events
	cdc, err := client.CdcSince(ctx, 0, 50)
	if err != nil {
		log.Fatalf("CDC poll failed: %v", err)
	}
	fmt.Printf("[CDC] events=%d latest_seq=%d\n", len(cdc.Events), cdc.LatestSeq)

	// 10. Cleanup test record (Logout runs via defer)
	del, err := client.Query(ctx,
		`DELETE FROM orders WHERE _id = $1`,
		map[string]any{"$1": "ord-101"},
		vartadb.LanguageSQL)
	if err != nil {
		log.Fatalf("delete failed: %v", err)
	}
	fmt.Printf("[Delete] affected=%d\n", del.Affected)
}
```

---

### 4.2. Java (`sdks/java`)

- **Package:** `io.vartadb.client` ([sdks/java/pom.xml](../sdks/java/pom.xml))
- **Prerequisites:** Java 17+ (`java.net.http.HttpClient`, zero external dependencies).

```sh
# Compile & run official Java SDK tests
mkdir -p /tmp/vartadb-java-test
javac -d /tmp/vartadb-java-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/java/src/test/java/io/vartadb/client/*.java
java -cp /tmp/vartadb-java-test io.vartadb.client.VartaClientTest
```

#### Complete 1-Cycle Example (`VartaJavaCycleExample.java`)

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

        // 1. Initialize TLS 1.3 client with CA pinning and 15s timeout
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

            // 6. SQL Insert & VartaQL Select
            client.query(
                    "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                    Map.of("$1", "ord-201", "$2", "Carol", "$3", 175000, "$4", "pending"),
                    QueryLanguage.SQL);

            Map<String, Object> rows = client.query(
                    "orders.filter(status == $status).take(10)",
                    Map.of("status", "pending"),
                    QueryLanguage.VARTAQL);
            System.out.println("[VartaQL Select] " + rows);

            // 7. SQL Update
            client.query(
                    "UPDATE orders SET status = $1 WHERE _id = $2",
                    Map.of("$1", "paid", "$2", "ord-201"),
                    QueryLanguage.SQL);

            // 8. AutoCloseable Transaction (auto-rolls back if closed before commit)
            try (VartaClient.VartaTransaction tx = client.beginTransaction()) {
                tx.query(
                        "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                        Map.of("$1", "ord-202", "$2", "David", "$3", 310000, "$4", "paid"),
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

            // 10. Cleanup test record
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
- **Prerequisites:** PHP 8.1+ with `ext-curl` and `ext-json`.

```sh
# Run lint & official PHP SDK test suite
php -l sdks/php/src/VartaClient.php sdks/php/src/Transaction.php sdks/php/src/VartaException.php
php sdks/php/tests/run_tests.php
```

#### Complete 1-Cycle Example (`cycle_example.php`)

```php
<?php

declare(strict_types=1);

require __DIR__ . '/sdks/php/src/VartaException.php';
require __DIR__ . '/sdks/php/src/Transaction.php';
require __DIR__ . '/sdks/php/src/VartaClient.php';

use VartaDB\VartaClient;
use VartaDB\VartaException;

$password = getenv('VARTADB_PASSWORD') ?: 'DevOwnerPass!2026';

// 1. Initialize TLS 1.3 client + CA certificate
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

    // 6. SQL Insert & VartaQL Select
    $client->query(
        'INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)',
        ['$1' => 'ord-301', '$2' => 'Elena', '$3' => 150000, '$4' => 'pending'],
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

    // 8. Transaction + Idempotency + Rollback on error
    $tx = $client->beginTransaction();
    try {
        $tx->query(
            'INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)',
            ['$1' => 'ord-302', '$2' => 'Frank', '$3' => 275000, '$4' => 'paid'],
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
- **Prerequisites:** .NET 8 SDK ([sdks/dotnet/VartaDB.Client/VartaDB.Client.csproj](../sdks/dotnet/VartaDB.Client/VartaDB.Client.csproj))

```sh
# Run official .NET 8 + ADO.NET tests
dotnet test sdks/dotnet/VartaDB.Client.Tests/VartaDB.Client.Tests.csproj
```

#### Complete 1-Cycle Example (`Program.cs` — Native Client + ADO.NET)

```csharp
using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using VartaDB.Client;

string caCert = "/tmp/vartadb-dev/tls/server.crt";
string password = Environment.GetEnvironmentVariable("VARTADB_PASSWORD") ?? "DevOwnerPass!2026";

// === Part A: Native VartaClient ===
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
        new Dictionary<string, object?> { ["$1"] = "ord-401", ["$2"] = "Grace", ["$3"] = 99000, ["$4"] = "pending" },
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
            new Dictionary<string, object?> { ["$1"] = "ord-402", ["$2"] = "Henry", ["$3"] = 180000, ["$4"] = "paid" },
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

// === Part B: ADO.NET (DbConnection / DbCommand / DbDataReader) ===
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
await using var delCmd = conn.CreateCommand();
delCmd.Transaction = adoTx;
delCmd.CommandText = "DELETE FROM orders WHERE _id = $1";
var pDel = delCmd.CreateParameter();
pDel.ParameterName = "$1";
pDel.Value = "ord-402";
delCmd.Parameters.Add(pDel);
await delCmd.ExecuteNonQueryAsync();
adoTx.Commit();
```

---

### 4.5. Ruby (`sdks/ruby`)

- **Gem / Module:** `VartaDB::Client`, `VartaDB::Transaction`, `VartaDB::Error` ([sdks/ruby/vartadb.gemspec](../sdks/ruby/vartadb.gemspec))
- **Prerequisites:** Ruby 2.6+ / 3.x (stdlib `json`, `net/http`, `openssl`).

```sh
# Run official Ruby SDK unit tests
ruby sdks/ruby/test/test_client.rb
```

#### Complete 1-Cycle Example (`cycle_example.rb`)

```ruby
# frozen_string_literal: true

$LOAD_PATH.unshift(File.expand_path("sdks/ruby/lib", __dir__))
require "vartadb"

password = ENV.fetch("VARTADB_PASSWORD", "DevOwnerPass!2026")

# 1. Initialize TLS 1.3 client with CA pinning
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

  # 6. SQL Insert & VartaQL Select
  client.query(
    "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
    { "$1" => "ord-501", "$2" => "Irene", "$3" => 85_000, "$4" => "pending" },
    "sql"
  )
  rows = client.query(
    "orders.filter(status == $status).take(10)",
    { "status" => "pending" },
    "vartaql"
  )
  puts "[VartaQL Select] #{rows}"

  # 7. SQL Update
  client.query(
    "UPDATE orders SET status = $1 WHERE _id = $2",
    { "$1" => "paid", "$2" => "ord-501" },
    "sql"
  )

  # 8. Transaction + Idempotency + Rollback
  tx = client.begin_transaction
  begin
    tx.query(
      "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
      { "$1" => "ord-502", "$2" => "Jack", "$3" => 125_000, "$4" => "paid" },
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

- **Headers:** [sdks/cpp/include/vartadb.h](../sdks/cpp/include/vartadb.h) (C11) & [sdks/cpp/include/vartadb.hpp](../sdks/cpp/include/vartadb.hpp) (C++17 RAII)
- **Prerequisites:** C11/C++17 compiler + `libcurl` + OpenSSL.

```sh
# Build static library & run official C/C++ tests
cd sdks/cpp
make
make test
```

#### Complete 1-Cycle C++17 Example (`cycle_example.cpp`)

```cpp
#include "vartadb.hpp"
#include <cstdlib>
#include <iostream>

int main() {
    const char *pw_env = std::getenv("VARTADB_PASSWORD");
    std::string password = pw_env ? pw_env : "DevOwnerPass!2026";

    try {
        // 1. Initialize TLS 1.3 client + CA pinning + 15000ms timeout
        vartadb::Client client("https://127.0.0.1:7443", "/tmp/vartadb-dev/tls/server.crt", 15000);

        // 2. Health check
        std::cout << "[Health] " << client.health() << "\n";

        // 3. Login
        client.login("admin", password);

        // 4. Multi-database selection
        std::cout << "[Databases] " << client.list_databases() << "\n";
        client.set_database("default");

        // 5. DDL Schema (SQL)
        client.query(
            "CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
            "{}", "sql");

        // 6. SQL Insert & VartaQL Select
        client.query(
            "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
            R"({"$1":"ord-601","$2":"Karen","$3":140000,"$4":"pending"})",
            "sql");

        std::string selected = client.query(
            "orders.filter(status == $status).take(10)",
            R"({"status":"pending"})",
            "vartaql");
        std::cout << "[VartaQL Select] " << selected << "\n";

        // 7. SQL Update
        client.query(
            "UPDATE orders SET status = $1 WHERE _id = $2",
            R"({"$1":"paid","$2":"ord-601"})",
            "sql");

        // 8. RAII Transaction (auto-rolls back in destructor if uncommitted)
        {
            auto tx = client.begin_transaction();
            tx->query(
                "INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
                R"({"$1":"ord-602","$2":"Liam","$3":220000,"$4":"paid"})",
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

Compile and run:

```sh
g++ -std=c++17 -O2 -Isdks/cpp/include cycle_example.cpp sdks/cpp/libvartadb.a -lcurl -o /tmp/cycle_cpp
/tmp/cycle_cpp
```

> For pure **C11**, use [vartadb.h](../sdks/cpp/include/vartadb.h): `varta_client_new`, `varta_client_login`, `varta_client_query`, `varta_client_begin_txn`, `varta_client_txn_query`, `varta_client_commit_txn`, `varta_client_rollback_txn`, `varta_client_cdc_since`, `varta_client_logout`, and always release allocated memory with `varta_result_free(&res)` and `varta_client_free(client)`.

---

### 4.7. Rust (`crates/varta-client`)

- **Crates:** `varta-client` + `varta-protocol` ([crates/varta-client/src/lib.rs](../crates/varta-client/src/lib.rs))

```sh
cargo test -p varta-client
```

#### Complete 1-Cycle Example (`main.rs`)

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

    // 1. Initialize TLS client with CA pinning and timeout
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

    // 5. SQL Insert & VartaQL Select
    let mut ins = BTreeMap::new();
    ins.insert("$1".into(), json!("ord-701"));
    ins.insert("$2".into(), json!("Maya"));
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

    // 7. MVCC Transaction + Rollback on failure
    let txn_id = client.begin_transaction().await?;
    let mut tparams = BTreeMap::new();
    tparams.insert("$1".into(), json!("ord-702"));
    tparams.insert("$2".into(), json!("Noah"));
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

    // 8. Poll CDC, 9. Cleanup & 10. Logout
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

- **Module:** `vartadb.client` (`VartaClient`, `VartaError`) ([sdks/python/vartadb/client.py](../sdks/python/vartadb/client.py))

```sh
PYTHONPATH=sdks/python python3 -m unittest discover -s sdks/python/tests -v
```

#### Complete 1-Cycle Example (`cycle_example.py`)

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
        params={"$1": "ord-801", "$2": "Olivia", "$3": 110000, "$4": "pending"},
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
            params={"$1": "ord-802", "$2": "Paul", "$3": 205000, "$4": "paid"},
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

#### Complete 1-Cycle Example (`cycle_example.ts`, Node 18+)

```ts
import { VartaClient, VartaError } from "@vartadb/sdk";

// For self-signed dev certs in Node.js, run with: NODE_EXTRA_CA_CERTS=/tmp/vartadb-dev/tls/server.crt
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
      { $1: "ord-901", $2: "Quinn", $3: 165000, $4: "pending" },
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
        { $1: "ord-902", $2: "Rachel", $3: 245000, $4: "paid" },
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

## Chapter 5 — Complete 1-Cycle Guides: Standard Database Drivers

### 5.1. JDBC Type-4 (`sdks/jdbc`)

- **Driver Class:** `io.vartadb.jdbc.VartaJdbcDriver` (auto-registered via `META-INF/services/java.sql.Driver`)
- **URL Format:** `jdbc:vartadb://host:port[/database][?caCert=...&language=sql&timeoutMs=15000&scheme=https]`
- **Key Capabilities:**
  - Automatically translates JDBC `?` placeholders (outside string literals `'...'`) to `$1, $2, ...`.
  - Maps `conn.setCatalog("db")` to the `X-Varta-Database` header.
  - Maps `conn.setAutoCommit(false)` / `commit()` / `rollback()` to MVCC `/v1/transactions`.

```sh
# Compile & run official JDBC Type-4 tests
mkdir -p /tmp/vartadb-jdbc-test
javac -d /tmp/vartadb-jdbc-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/jdbc/src/main/java/io/vartadb/jdbc/*.java \
  sdks/jdbc/src/test/java/io/vartadb/jdbc/*.java
cp -r sdks/jdbc/src/main/resources/* /tmp/vartadb-jdbc-test/
java -cp /tmp/vartadb-jdbc-test io.vartadb.jdbc.VartaJdbcTest
```

#### Complete 1-Cycle Example (`VartaJdbcCycleExample.java`)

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

            // Parameterized Insert via JDBC (?)
            try (PreparedStatement ins = conn.prepareStatement(
                    "INSERT INTO orders (_id, customer, total, status) VALUES (?, ?, ?, ?)")) {
                ins.setString(1, "ord-jdbc-1");
                ins.setString(2, "Nadia");
                ins.setLong(3, 350000L);
                ins.setString(4, "pending");
                ins.executeUpdate();
            }

            // Explicit JDBC Transaction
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

            // Query results & handle NULL cleanly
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
        } // close() automatically logs out
    }
}
```

---

### 5.2. Native ODBC 3.x (`sdks/odbc`)

- **Shared Library:** `sdks/odbc/libvartadb_odbc.dylib` (macOS) or `libvartadb_odbc.so` (Linux)
- **Prerequisites:** `unixODBC` + `libcurl` + OpenSSL

```sh
# Build & run official ODBC 3.x tests
cd sdks/odbc
make
make test
```

#### `odbcinst.ini` & `odbc.ini` Configuration

See [odbcinst.ini.example](../sdks/odbc/odbcinst.ini.example) and [odbc.ini.example](../sdks/odbc/odbc.ini.example):

```ini
# ~/.odbcinst.ini
[VartaDB ODBC Driver]
Description = Native VartaDB ODBC 3.x Driver over HTTPS/TLS 1.3
Driver      = /Users/daniel/DEV/VARTADB/sdks/odbc/libvartadb_odbc.dylib
```

```ini
# ~/.odbc.ini
[VartaDB_Ecommerce]
Driver    = VartaDB ODBC Driver
Server    = https://127.0.0.1:7443
Database  = ecommerce
UID       = admin
CaCert    = /tmp/vartadb-dev/tls/server.crt
Language  = sql
TimeoutMs = 15000
```

#### Complete 1-Cycle C11 ODBC Example (`odbc_cycle.c`)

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

    // 1. DDL
    if (!SQL_SUCCEEDED(SQLExecDirect(stmt,
        (SQLCHAR *)"CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        SQL_NTS))) die_odbc(SQL_HANDLE_STMT, stmt, "DDL");

    // 2. Manual Transaction (AUTOCOMMIT OFF -> INSERT -> COMMIT)
    SQLSetConnectAttr(dbc, SQL_ATTR_AUTOCOMMIT, (SQLPOINTER)SQL_AUTOCOMMIT_OFF, 0);
    if (!SQL_SUCCEEDED(SQLExecDirect(stmt,
        (SQLCHAR *)"INSERT INTO orders (_id, customer, total, status) VALUES ('ord-odbc-1', 'Owen', 510000, 'paid')",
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

## Chapter 6 — Complete 1-Cycle Guides: BI Connectors

### 6.1. Microsoft Power BI (`connectors/powerbi`)

Power BI Desktop supports two official integration paths into VartaDB (`/v1` HTTPS/TLS 1.3):

#### Option A: Power Query M Custom Connector ([VartaDB.pq](../connectors/powerbi/VartaDB.pq))

1. **Build the `.mez` package:**
   - Open `connectors/powerbi/` in the Power Query SDK (VS Code *Power Query SDK* or Visual Studio).
   - Build the project to produce `VartaDB.mez`.
   - Copy `VartaDB.mez` to `%USERPROFILE%\Documents\Power BI Desktop\Custom Connectors\`.
   - In Power BI Desktop: **File → Options → Security → Data Extensions**, allow the verified extension (or enable local development extensions when testing with a dev certificate).
2. **Complete 1-Cycle Workflow in Power BI Desktop:**
   - Select **Get Data → Other → VartaDB**, enter `serverUrl` (`https://127.0.0.1:7443`) and `database` (`ecommerce`).
   - When prompted for credentials, select **Basic (`UsernamePassword`)**, enter `admin` and your password. The connector calls `POST /v1/auth/login` and rejects non-loopback `http://` URLs.
   - Browse tables from the Navigation Table (`GET /v1/catalog`), or run a bounded SQL/VartaQL query in **Power Query Editor** as shown in [VartaDB.query.pq](../connectors/powerbi/VartaDB.query.pq):

```powerquery
let
    // 1. Browse all collections in the 'ecommerce' database
    Catalog = VartaDB.Contents("https://127.0.0.1:7443", "ecommerce"),
    // 2. Or execute bounded SQL S1/S2
    OrdersSql = VartaDB.Query(
        "https://127.0.0.1:7443",
        "SELECT _id, customer, total, status FROM orders WHERE status = 'paid' LIMIT 500",
        "sql",
        "ecommerce"
    ),
    // 3. Or execute native VartaQL
    OrdersVql = VartaDB.Query(
        "https://127.0.0.1:7443",
        "orders.take(500)",
        "vartaql",
        "ecommerce"
    )
in
    OrdersSql
```

   - Click **Close & Apply**, build your dashboard visuals, and click **Refresh** anytime to pull updated snapshots.

#### Option B: ODBC DSN Path

If you prefer not to deploy `.mez`, register an ODBC DSN using `sdks/odbc` and choose **Get Data → Other → ODBC → VartaDB_Ecommerce** in Power BI Desktop.

---

### 6.2. Tableau (`connectors/tableau`)

The Tableau connector package (`vartadb_jdbc`) connects Tableau Desktop / Tableau Server to VartaDB using the **JDBC Type-4 Driver** ([sdks/jdbc/](../sdks/jdbc/README.md)) and metadata defined in [manifest.xml](../connectors/tableau/manifest.xml) and [dialect.tdd](../connectors/tableau/dialect.tdd).

#### Installation & Complete 1-Cycle Usage

1. **Build & install the JDBC driver into Tableau's `Drivers` directory:**
   ```sh
   mkdir -p /tmp/vartadb-jdbc-dist ~/Library/Tableau/Drivers
   javac -d /tmp/vartadb-jdbc-dist \
     sdks/java/src/main/java/io/vartadb/client/*.java \
     sdks/jdbc/src/main/java/io/vartadb/jdbc/*.java
   cp -r sdks/jdbc/src/main/resources/* /tmp/vartadb-jdbc-dist/
   jar cf ~/Library/Tableau/Drivers/vartadb-jdbc-0.1.0-alpha.jar -C /tmp/vartadb-jdbc-dist .
   ```
   *(On Windows, copy to `C:\Program Files\Tableau\Drivers\`; on Linux, copy to `/opt/tableau/tableau_driver/jdbc/`).*
2. **Load the Tableau connector plugin:**
   - Package [connectors/tableau/](../connectors/tableau/) using Tableau Connector SDK (`taco pack`), **or** launch Tableau Desktop in dev mode:
     ```sh
     /Applications/Tableau\ Desktop*.app/Contents/MacOS/Tableau -DConnectPluginsPath=/Users/daniel/DEV/VARTADB/connectors/tableau
     ```
3. **Connect & Visualize (1 Cycle):**
   - Go to **Connect → To a Server → VartaDB (JDBC)** and enter:
     - **Server:** `127.0.0.1` (or your production TLS hostname)
     - **Port:** `7443`
     - **Database:** `ecommerce`
     - **Username / Password:** `admin` / your password
     - **CA Certificate:** `/tmp/vartadb-dev/tls/server.crt`
   - Drag the `orders` table onto the **Data Source** canvas, or click **New Custom SQL** (`SELECT _id, customer, total, status FROM orders`).
   - Open **Sheet 1**, create charts/aggregations, and trigger **Refresh** (or schedule Extract Refreshes on Tableau Server).

Alternative without `.taco`: choose **Other Databases (ODBC)** in Tableau using a DSN configured via `sdks/odbc`.

---

## Chapter 7 — Complete 1-Cycle Guides: Streaming & Orchestration

### 7.1. Apache Kafka Connect (`connectors/kafka`)

Provides a resumable **CDC Source** (`VartaCdcSourceEngine`) polling `/v1/cdc` sequentially (`after_seq`) and an **Idempotent Sink** (`VartaSinkWriter`) committing batches atomically via `/v1/transactions` with `GET /v1/idempotency/{request_id}` replay protection.

```sh
# Compile & run official Kafka Connector tests
mkdir -p /tmp/vartadb-kafka-test
javac -d /tmp/vartadb-kafka-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/kafka/src/main/java/io/vartadb/kafka/*.java \
  connectors/kafka/src/test/java/io/vartadb/kafka/*.java
java -cp /tmp/vartadb-kafka-test io.vartadb.kafka.VartaKafkaConnectorTest
```

#### Complete 1-Cycle Example (`KafkaCycleExample.java`)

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

        // 1. Configure TLS 1.3 + topic prefix + batch limit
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

        // 2. Sink: write batch atomically & idempotently (safe on at-least-once Kafka Connect retries)
        try (VartaSinkWriter sink = new VartaSinkWriter(cfg)) {
            List<Map<String, Object>> batch = List.of(
                    Map.of("_id", "kfk-101", "customer", "Peter", "total", 120000, "status", "paid"),
                    Map.of("_id", "kfk-102", "customer", "Sofia", "total", 230000, "status", "paid"));
            long seq = sink.upsertBatch("orders", batch, "kafka-partition0-offset-100");
            System.out.println("[Kafka Sink] committed commit_seq=" + seq);
        }

        // 3. CDC Source: poll committed events from seq=0 into 'varta.<collection>' records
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

Provides a **Checkpointable CDC Source** (`VartaFlinkCdcSource`) with `snapshotState()` / `restoreState()` and a **Checkpoint-Aligned Idempotent Sink** (`VartaFlinkTransactionalSink`) generating deterministic `request_id = "flink-<jobTaskId>-ckpt-<checkpointId>"`.

```sh
# Compile & run official Flink Connector tests
mkdir -p /tmp/vartadb-flink-test
javac -d /tmp/vartadb-flink-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/flink/src/main/java/io/vartadb/flink/*.java \
  connectors/flink/src/test/java/io/vartadb/flink/*.java
java -cp /tmp/vartadb-flink-test io.vartadb.flink.VartaFlinkConnectorTest
```

#### Complete 1-Cycle Example (`FlinkCycleExample.java`)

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

        // 1. Checkpoint-bound Flink Sink (safe across subtask restarts)
        try (VartaFlinkTransactionalSink sink = new VartaFlinkTransactionalSink(
                url, "ecommerce", "admin", password, caCert, "orders-writer-0", Duration.ofSeconds(15))) {
            long seq = sink.commitCheckpointBatch(
                    42L,
                    "orders",
                    List.of(Map.of("_id", "flk-42", "customer", "Victor", "total", 540000, "status", "paid")));
            System.out.println("[Flink Sink] checkpoint=42 commit_seq=" + seq);
        }

        // 2. Checkpointable Flink CDC Source with restore & snapshot state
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

The official Airflow provider (`vartadb_provider`) wraps the TLS-first Python SDK (`sdks/python`) via `VartaDBHook`, `VartaDBQueryOperator`, and `VartaDBCdcSensor`.

```sh
# Run official Airflow Provider unit tests
PYTHONPATH=sdks/python:connectors/airflow \
  python3 -m unittest discover -s connectors/airflow/tests -v
```

#### Step 1: Register the Connection in Airflow CLI

```sh
airflow connections add vartadb_default \
  --conn-type vartadb \
  --conn-host 127.0.0.1 \
  --conn-port 7443 \
  --conn-login admin \
  --conn-password 'DevOwnerPass!2026' \
  --conn-extra '{"scheme":"https","ca_cert_path":"/tmp/vartadb-dev/tls/server.crt","timeout_seconds":15}'
```

#### Step 2: Complete 1-Cycle Airflow DAG (`dags/vartadb_orders_etl.py`)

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
    # 1. Ensure schema exists
    ensure_schema = VartaDBQueryOperator(
        task_id="ensure_schema",
        vartadb_conn_id="vartadb_default",
        statement="CREATE TABLE IF NOT EXISTS orders (_id TEXT PRIMARY KEY, customer TEXT, total BIGINT, status TEXT)",
        language="sql",
    )

    # 2. Insert daily parameterized record
    insert_order = VartaDBQueryOperator(
        task_id="insert_order",
        vartadb_conn_id="vartadb_default",
        statement="INSERT INTO orders (_id, customer, total, status) VALUES ($1, $2, $3, $4)",
        params={"$1": "ord-af-{{ ds_nodash }}", "$2": "Wendy", "$3": 290000, "$4": "paid"},
        language="sql",
    )

    # 3. Wait for committed CDC event
    wait_cdc = VartaDBCdcSensor(
        task_id="wait_cdc_event",
        vartadb_conn_id="vartadb_default",
        after_seq=0,
        poke_interval=10,
        timeout=120,
    )

    # 4. Run summary aggregation via VartaDBHook and close session cleanly
    @task
    def summarize_orders() -> dict:
        hook = VartaDBHook(vartadb_conn_id="vartadb_default")
        try:
            return hook.run_query(
                "SELECT status, COUNT(*) AS order_count FROM orders GROUP BY status",
                language="sql",
            )
        finally:
            hook.close()

    ensure_schema >> insert_order >> wait_cdc >> summarize_orders()
```

---

## Chapter 8 — Error Handling (`ErrorCode`), Production Security & Troubleshooting

### 8.1. `/v1` Error Codes & Recovery Actions

| Error Code | Meaning | Recommended Action |
|---|---|---|
| `UNAUTHENTICATED` | Missing/expired token or invalid credentials | Re-authenticate via `login`. Never bypass auth or log passwords. |
| `FORBIDDEN` / `08001` | RBAC permission denied, or plaintext `http://` attempted on a non-loopback host | Switch to `https://` + TLS 1.3; verify account role (`admin`/`writer`/`reader`) and database grants. |
| `INVALID_QUERY` | SQL/VartaQL syntax error, unsupported language, or invalid parameter binding | Fix statement syntax or parameter types; always use bound parameters (`$1` / `$param`). |
| `NOT_FOUND` | Collection, database, or transaction ID not found | Verify active database (`X-Varta-Database`) and collection via `/v1/catalog` or `/v1/databases`. |
| `CONFLICT` | MVCC write-write conflict or resource already exists | Safe to ignore when expected on idempotent `createDatabase`; for MVCC write conflicts, `rollback` and retry with fresh reads. |
| `DEADLINE_EXCEEDED` | Request exceeded client/server timeout or was cancelled | Increase timeout for large batches, enforce `LIMIT`/pagination, and monitor server load. |
| `UNKNOWN_COMMIT` | Connection lost during `commit`; **commit outcome is uncertain** | **NEVER blindly retry a mutation!** Call `GET /v1/idempotency/{request_id}` (`lookupRequestId`) to reconcile whether the transaction committed. |
| `UNSUPPORTED_FEATURE` | Requested SQL/VartaQL clause or capability is not yet implemented in the engine | Check verified engine capabilities in [FEATURES_AND_SPECIFICATIONS.md](FEATURES_AND_SPECIFICATIONS.md) and [KNOWN_LIMITATIONS.md](KNOWN_LIMITATIONS.md). |
| `STORAGE_ERROR` | Transport/TLS/I/O failure or CA certificate validation error | Check `server.crt` path, certificate Subject Alternative Names (SANs), port `7443` reachability, and `/v1/health`. |

### 8.2. Production Security Checklist

1. **Enforce HTTPS / TLS 1.3** — Use trusted internal or public CAs; plaintext `http://` is blocked for non-loopback hosts (`08001`).
2. **Least Privilege & Database Isolation** — Do not configure application services or BI dashboards with `owner`/`admin` accounts; issue scoped `reader` accounts for Power BI, Tableau, and read-only Airflow tasks.
3. **Always Use Parameterized Queries** — Use `$1, $2` (SQL), `$name` (VartaQL), or `?` (JDBC) to eliminate query injection.
4. **Bound Result Sizes (`LIMIT` / `take`)** — Always specify explicit row limits on BI connectors, editors, and API queries.
5. **Idempotent Critical Writes & Sinks** — Supply a deterministic `request_id` on `commit` and reconcile uncertain timeouts via `/v1/idempotency/{request_id}`.

### 8.3. Quick Troubleshooting

- **TLS certificate validation failure (`TLS error` / `PKIX path building failed` / `SSLHandshakeException`):**
  Ensure `server.crt` includes the target hostname/IP in its Subject Alternative Name extension (`DNS:localhost,IP:127.0.0.1` or your server DNS name) and that the application process has read permission on `caCertPath`.
- **Queries hit `default` even after creating a secondary database:**
  Ensure `setDatabase("db_name")` (Go/Java/PHP/.NET/Ruby/C++), `setCatalog("db_name")` (JDBC), or `Database=db_name` (ODBC/Power BI/Tableau) is set prior to executing queries.
- **ODBC driver not found on macOS/Linux:**
  Run `odbcinst -j` to confirm `~/.odbcinst.ini` and `~/.odbc.ini` point to the compiled `libvartadb_odbc.dylib` (macOS) or `libvartadb_odbc.so` (Linux) path.
