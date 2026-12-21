package go_pgx_qual

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func httpBase(t *testing.T) string {
	t.Helper()
	u := os.Getenv("VARTADB_HTTP_URL")
	if u == "" {
		t.Fatal("VARTADB_HTTP_URL must be set")
	}
	return strings.TrimRight(u, "/")
}

func pgDSN(t *testing.T, password string) string {
	t.Helper()
	addr := os.Getenv("VARTADB_PG_ADDR")
	if addr == "" {
		t.Fatal("VARTADB_PG_ADDR must be set")
	}
	user := os.Getenv("VARTADB_USER")
	if user == "" {
		user = "varta"
	}
	return fmt.Sprintf("postgres://%s:%s@%s/default?sslmode=disable", url.QueryEscape(user), url.QueryEscape(password), addr)
}

func ownerPass(t *testing.T) string {
	t.Helper()
	p := os.Getenv("VARTADB_PASSWORD")
	if p == "" {
		t.Fatal("VARTADB_PASSWORD must be set")
	}
	return p
}

func httpJSON(t *testing.T, method, url, token string, body any) (int, []byte) {
	t.Helper()
	var r io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("marshal: %v", err)
		}
		r = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(context.Background(), method, url, r)
	if err != nil {
		t.Fatalf("new req: %v", err)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	c := &http.Client{Timeout: 10 * time.Second}
	resp, err := c.Do(req)
	if err != nil {
		t.Fatalf("%s %s: %v", method, url, err)
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	return resp.StatusCode, raw
}

func httpLogin(t *testing.T, base, pass string) string {
	t.Helper()
	user := os.Getenv("VARTADB_USER")
	if user == "" {
		user = "varta"
	}
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/auth/login", "", map[string]string{
		"username": user,
		"password": pass,
	})
	if code != http.StatusOK {
		t.Fatalf("http login status=%d body=%s", code, string(raw))
	}
	var out struct {
		Token string `json:"token"`
	}
	if err := json.Unmarshal(raw, &out); err != nil || out.Token == "" {
		t.Fatalf("decode login: err=%v body=%s", err, string(raw))
	}
	return out.Token
}

func httpExec(t *testing.T, base, token, sql string) (int, []byte) {
	t.Helper()
	return httpJSON(t, http.MethodPost, base+"/v1/query", token, map[string]any{
		"vql":      sql,
		"params":   map[string]any{},
		"language": "sql",
	})
}

func TestCrossProtocolHTTPCreatePGWireInsertHTTPRead(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	base := httpBase(t)
	pass := ownerPass(t)
	tok := httpLogin(t, base, pass)

	// 1. Create table via HTTP API
	code, raw := httpExec(t, base, tok,
		"CREATE TABLE xproto (_id TEXT PRIMARY KEY, label TEXT NOT NULL, qty BIGINT NOT NULL);")
	if code != http.StatusOK {
		t.Fatalf("HTTP CREATE TABLE status=%d body=%s", code, string(raw))
	}

	// 2. Insert via real pgx/v5 over PGWire
	conn, err := pgx.Connect(ctx, pgDSN(t, pass))
	if err != nil {
		t.Fatalf("pgx.Connect: %v", err)
	}
	defer conn.Close(ctx)

	if _, err := conn.Exec(ctx,
		"INSERT INTO xproto (_id, label, qty) VALUES ('xp-1', 'AlphaWidget', 7);"); err != nil {
		t.Fatalf("pgx INSERT: %v", err)
	}

	// 3. Read committed row via HTTP API (proves single authoritative Engine!)
	code, raw = httpExec(t, base, tok, "SELECT _id, label, qty FROM xproto WHERE _id = 'xp-1';")
	if code != http.StatusOK || !strings.Contains(string(raw), "AlphaWidget") {
		t.Fatalf("HTTP SELECT did not see pgx INSERT: status=%d body=%s", code, string(raw))
	}

	// 4. Update row via HTTP API
	code, raw = httpExec(t, base, tok, "UPDATE xproto SET qty = 42 WHERE _id = 'xp-1';")
	if code != http.StatusOK {
		t.Fatalf("HTTP UPDATE status=%d body=%s", code, string(raw))
	}

	// 5. Read updated row via pgx/v5
	var qty int64
	if err := conn.QueryRow(ctx, "SELECT qty FROM xproto WHERE _id = 'xp-1';").Scan(&qty); err != nil {
		t.Fatalf("pgx SELECT updated row: %v", err)
	}
	if qty != 42 {
		t.Fatalf("expected qty=42 via pgx after HTTP UPDATE, got %d", qty)
	}
	t.Logf("cross-protocol HTTP <-> pgx/v5 verified: qty=%d", qty)
}

func TestPgxWrongPasswordRejected(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, pgDSN(t, "wrong-password-123"))
	if err == nil {
		_ = conn.Close(ctx)
		t.Fatal("expected wrong password to be rejected over PGWire")
	}
	t.Logf("wrong password rejected as expected: %v", err)
}

func TestPgxSecurityControlsEmptyUnknownAndRecovery(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()

	addr := os.Getenv("VARTADB_PG_ADDR")
	pass := ownerPass(t)

	// 1. Empty password must fail closed
	emptyDSN := fmt.Sprintf("postgres://varta:@%s/default?sslmode=disable", addr)
	if conn, err := pgx.Connect(ctx, emptyDSN); err == nil {
		_ = conn.Close(ctx)
		t.Fatal("empty password unexpectedly authenticated over PGWire")
	} else {
		t.Logf("empty password rejected: %v", err)
	}

	// 2. Unknown username with valid owner password must fail closed (no fallback creds!)
	unknownDSN := fmt.Sprintf("postgres://ghost_user:%s@%s/default?sslmode=disable", url.QueryEscape(pass), addr)
	if conn, err := pgx.Connect(ctx, unknownDSN); err == nil {
		_ = conn.Close(ctx)
		t.Fatal("unknown username unexpectedly authenticated over PGWire")
	} else {
		t.Logf("unknown username rejected: %v", err)
	}

	// 3. Repeated failed authentication (20x distinct unknown users) must not leak
	// sessions/permits or break valid login for the owner account.
	for i := 0; i < 20; i++ {
		badDSN := fmt.Sprintf("postgres://burst_unknown_%d:bad-attempt-%d@%s/default?sslmode=disable", i, i, addr)
		if c, err := pgx.Connect(ctx, badDSN); err == nil {
			_ = c.Close(ctx)
			t.Fatalf("failed-auth burst iteration %d unexpectedly succeeded", i)
		}
	}

	// 4. Valid credentials must still succeed after repeated failed auth (clean session/permit release)
	conn, err := pgx.Connect(ctx, pgDSN(t, pass))
	if err != nil {
		t.Fatalf("valid auth failed after rejected attempts: %v", err)
	}
	defer conn.Close(ctx)
	var one int64
	if err := conn.QueryRow(ctx, "SELECT qty FROM xproto WHERE _id = 'xp-1';").Scan(&one); err != nil || one != 42 {
		t.Fatalf("recovery query failed: val=%d err=%v", one, err)
	}
	t.Logf("post-rejection recovery verified after 22 rejected attempts: SELECT qty -> %d", one)
}

func TestPgxLoginThrottlingAfterMaxFailures(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()

	addr := os.Getenv("VARTADB_PG_ADDR")
	throttled := false
	for i := 0; i < 8; i++ {
		badDSN := fmt.Sprintf("postgres://throttle_probe:wrong-%d@%s/default?sslmode=disable", i, addr)
		conn, err := pgx.Connect(ctx, badDSN)
		if err == nil {
			_ = conn.Close(ctx)
			t.Fatalf("throttle probe attempt %d unexpectedly succeeded", i)
		}
		if strings.Contains(err.Error(), "throttled") || strings.Contains(err.Error(), "53300") {
			throttled = true
			t.Logf("account login throttling triggered on attempt %d: %v", i+1, err)
			break
		}
	}
	if !throttled {
		t.Fatal("expected login throttling (SQLSTATE 53300) after repeated failures on same username")
	}
}

func TestPgxPoolCrudAndTransactions(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	pass := ownerPass(t)
	pool, err := pgxpool.New(ctx, pgDSN(t, pass))
	if err != nil {
		t.Fatalf("pgxpool.New: %v", err)
	}
	defer pool.Close()

	if _, err := pool.Exec(ctx,
		"CREATE TABLE pgx_items (_id TEXT PRIMARY KEY, val BIGINT NOT NULL);"); err != nil {
		t.Fatalf("pool CREATE TABLE: %v", err)
	}
	if _, err := pool.Exec(ctx,
		"INSERT INTO pgx_items (_id, val) VALUES ('p1', 10);"); err != nil {
		t.Fatalf("pool INSERT: %v", err)
	}

	// Rollback transaction
	tx1, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("pool.Begin tx1: %v", err)
	}
	if _, err := tx1.Exec(ctx, "UPDATE pgx_items SET val = 999 WHERE _id = 'p1';"); err != nil {
		_ = tx1.Rollback(ctx)
		t.Fatalf("tx1 UPDATE: %v", err)
	}
	if err := tx1.Rollback(ctx); err != nil {
		t.Fatalf("tx1 Rollback: %v", err)
	}

	var val int64
	if err := pool.QueryRow(ctx, "SELECT val FROM pgx_items WHERE _id = 'p1';").Scan(&val); err != nil {
		t.Fatalf("SELECT after rollback: %v", err)
	}
	if val != 10 {
		t.Fatalf("expected val=10 after rollback, got %d", val)
	}

	// Commit transaction
	tx2, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("pool.Begin tx2: %v", err)
	}
	if _, err := tx2.Exec(ctx, "UPDATE pgx_items SET val = 77 WHERE _id = 'p1';"); err != nil {
		_ = tx2.Rollback(ctx)
		t.Fatalf("tx2 UPDATE: %v", err)
	}
	if err := tx2.Commit(ctx); err != nil {
		t.Fatalf("tx2 Commit: %v", err)
	}
	if err := pool.QueryRow(ctx, "SELECT val FROM pgx_items WHERE _id = 'p1';").Scan(&val); err != nil {
		t.Fatalf("SELECT after commit: %v", err)
	}
	if val != 77 {
		t.Fatalf("expected val=77 after commit, got %d", val)
	}

	// Concurrent pool inserts
	const workers = 8
	var wg sync.WaitGroup
	errs := make(chan error, workers)
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			stmt := fmt.Sprintf("INSERT INTO pgx_items (_id, val) VALUES ('c-%d', %d);", id, id*10)
			if _, err := pool.Exec(ctx, stmt); err != nil {
				errs <- fmt.Errorf("worker %d: %w", id, err)
			}
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
}
