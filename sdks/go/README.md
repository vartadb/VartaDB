# VartaDB Go Connector (`sdks/go`)

Zero-dependency, TLS-1.3-first Go connector for the VartaDB `/v1` HTTP JSON API (`go 1.22+`).

## Features

- Enforces TLS 1.3 minimum (`crypto/tls`) with optional custom CA certificate (`WithCACertFile`)
- Supports **VartaQL** (`LanguageVartaQL`) and **SQL S1/S2** (`LanguageSQL`) with bound parameters
- Full transaction lifecycle (`BeginTransaction`, `Query`, `Commit` with idempotency `request_id`, `Rollback`)
- Multi-database scoping (`WithDatabase` / `SetDatabase` via `X-Varta-Database`, `ListDatabases`, `CreateDatabase`, `DeleteDatabase`)
- CDC (`CdcSince`), idempotency lookup (`LookupRequestID`), `/v1/capabilities`, `/v1/health`, `/v1/ready`, `/v1/metrics`
- Maps context timeouts & cancellations cleanly to `VartaError{Code: "DEADLINE_EXCEEDED"}`

## Quick Usage

```go
package main

import (
	"context"
	"log"
	"time"

	vartadb "github.com/vartadb/VartaDB/sdks/go"
)

func main() {
	client, err := vartadb.NewClient(
		"https://127.0.0.1:7443",
		vartadb.WithCACertFile("/path/to/server.crt"),
		vartadb.WithTimeout(10*time.Second),
	)
	if err != nil {
		log.Fatal(err)
	}

	ctx := context.Background()
	if _, err := client.Login(ctx, "admin", "password"); err != nil {
		log.Fatal(err)
	}
	defer client.Logout(ctx)

	res, err := client.Query(ctx, "SELECT _id, name FROM users WHERE age >= $1", map[string]any{"$1": 21}, vartadb.LanguageSQL)
	if err != nil {
		log.Fatal(err)
	}
	log.Printf("rows=%d", res.TotalRows)
}
```

## Run Tests

```sh
cd sdks/go && go test -v ./...
```
