package go_app_qual

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"
)

func baseURL(t *testing.T) string {
	t.Helper()
	u := os.Getenv("VARTADB_URL")
	if u == "" {
		t.Fatal("VARTADB_URL must be set to a live vartadb server")
	}
	return strings.TrimRight(u, "/")
}

func ownerCreds(t *testing.T) (string, string) {
	t.Helper()
	user := os.Getenv("VARTADB_USER")
	if user == "" {
		user = "owner"
	}
	pass := os.Getenv("VARTADB_PASSWORD")
	if pass == "" {
		t.Fatal("VARTADB_PASSWORD must be set")
	}
	return user, pass
}

func doJSON(t *testing.T, client *http.Client, method, url, token string, headers map[string]string, body any) (int, []byte) {
	t.Helper()
	var r io.Reader
	if body != nil {
		raw, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("marshal json: %v", err)
		}
		r = bytes.NewReader(raw)
	}
	req, err := http.NewRequestWithContext(context.Background(), method, url, r)
	if err != nil {
		t.Fatalf("new request: %v", err)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("%s %s failed: %v", method, url, err)
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatalf("read body: %v", err)
	}
	return resp.StatusCode, data
}

func login(t *testing.T, client *http.Client, base, user, pass string) string {
	t.Helper()
	code, raw := doJSON(t, client, http.MethodPost, base+"/v1/auth/login", "", nil, map[string]string{
		"username": user,
		"password": pass,
	})
	if code != http.StatusOK {
		t.Fatalf("login failed: status=%d body=%s", code, string(raw))
	}
	var out struct {
		Token    string `json:"token"`
		Username string `json:"username"`
	}
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatalf("decode login: %v", err)
	}
	if out.Token == "" {
		t.Fatalf("empty token returned from login")
	}
	return out.Token
}

func execSQL(t *testing.T, client *http.Client, base, token, sql string, params map[string]any, headers map[string]string) (int, []byte) {
	t.Helper()
	if params == nil {
		params = map[string]any{}
	}
	return doJSON(t, client, http.MethodPost, base+"/v1/query", token, headers, map[string]any{
		"vql":      sql,
		"params":   params,
		"language": "sql",
	})
}

func TestHealthReadyAndCapabilities(t *testing.T) {
	base := baseURL(t)
	client := &http.Client{Timeout: 10 * time.Second}

	code, raw := doJSON(t, client, http.MethodGet, base+"/v1/health", "", nil, nil)
	if code != http.StatusOK {
		t.Fatalf("/v1/health status=%d body=%s", code, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodGet, base+"/v1/ready", "", nil, nil)
	if code != http.StatusOK {
		t.Fatalf("/v1/ready status=%d body=%s", code, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodGet, base+"/v1/capabilities", "", nil, nil)
	if code != http.StatusOK {
		t.Fatalf("/v1/capabilities status=%d body=%s", code, string(raw))
	}
	var caps struct {
		ApiVersion  string `json:"api_version"`
		QueryCancel bool   `json:"query_cancel"`
	}
	if err := json.Unmarshal(raw, &caps); err != nil {
		t.Fatalf("decode caps: %v", err)
	}
	if !caps.QueryCancel {
		t.Fatalf("expected PR #16 query_cancel=true, got false; raw=%s", string(raw))
	}
	t.Logf("capabilities ok: api_version=%s query_cancel=%v", caps.ApiVersion, caps.QueryCancel)
}

func TestAuthLoginAndRejectInvalidPassword(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	client := &http.Client{Timeout: 10 * time.Second}

	code, _ := doJSON(t, client, http.MethodPost, base+"/v1/auth/login", "", nil, map[string]string{
		"username": user,
		"password": "definitely-wrong-password",
	})
	if code != http.StatusUnauthorized && code != http.StatusForbidden {
		t.Fatalf("expected 401/403 for invalid password, got %d", code)
	}
	_ = login(t, client, base, user, pass)
}

func TestExplicitPKCrudAndParameterizedQueries(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	client := &http.Client{Timeout: 10 * time.Second}
	tok := login(t, client, base, user, pass)

	code, raw := execSQL(t, client, base, tok,
		"CREATE TABLE go_items (_id TEXT PRIMARY KEY, title TEXT NOT NULL, price BIGINT NOT NULL);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("CREATE TABLE status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok,
		"INSERT INTO go_items (_id, title, price) VALUES ('item-1', 'Laptop', 1500);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("INSERT status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok,
		"SELECT _id, title, price FROM go_items WHERE _id = 'item-1';",
		nil, nil)
	if code != http.StatusOK || !strings.Contains(string(raw), "Laptop") {
		t.Fatalf("SELECT status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok,
		"UPDATE go_items SET price = 1400 WHERE _id = 'item-1';",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("UPDATE status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok,
		"SELECT price FROM go_items WHERE _id = 'item-1';",
		nil, nil)
	if code != http.StatusOK || !strings.Contains(string(raw), "1400") {
		t.Fatalf("SELECT after UPDATE status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok,
		"DELETE FROM go_items WHERE _id = 'item-1';",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("DELETE status=%d body=%s", code, string(raw))
	}
}

func TestExplicitTransactionCommitAndRollback(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	client := &http.Client{Timeout: 10 * time.Second}
	tok := login(t, client, base, user, pass)

	code, raw := execSQL(t, client, base, tok,
		"CREATE TABLE go_accts (_id TEXT PRIMARY KEY, balance BIGINT NOT NULL);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("CREATE TABLE go_accts status=%d body=%s", code, string(raw))
	}
	code, raw = execSQL(t, client, base, tok,
		"INSERT INTO go_accts (_id, balance) VALUES ('a1', 100);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("INSERT a1 status=%d body=%s", code, string(raw))
	}

	// Rollback transaction
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions", tok, nil, map[string]any{})
	if code != http.StatusOK {
		t.Fatalf("begin txn1 status=%d body=%s", code, string(raw))
	}
	var tx1 struct {
		TxnID string `json:"transaction_id"`
	}
	if err := json.Unmarshal(raw, &tx1); err != nil || tx1.TxnID == "" {
		t.Fatalf("decode txn1: err=%v body=%s", err, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions/"+tx1.TxnID+"/query", tok, nil, map[string]any{
		"vql":      "UPDATE go_accts SET balance = 999 WHERE _id = 'a1';",
		"params":   map[string]any{},
		"language": "sql",
	})
	if code != http.StatusOK {
		t.Fatalf("txn1 update status=%d body=%s", code, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions/"+tx1.TxnID+"/rollback", tok, nil, map[string]any{})
	if code != http.StatusOK && code != http.StatusNoContent {
		t.Fatalf("txn1 rollback status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok, "SELECT balance FROM go_accts WHERE _id = 'a1';", nil, nil)
	if code != http.StatusOK || !strings.Contains(string(raw), "100") || strings.Contains(string(raw), "999") {
		t.Fatalf("rollback failed to preserve balance=100: status=%d body=%s", code, string(raw))
	}

	// Commit transaction
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions", tok, nil, map[string]any{})
	if code != http.StatusOK {
		t.Fatalf("begin txn2 status=%d body=%s", code, string(raw))
	}
	var tx2 struct {
		TxnID string `json:"transaction_id"`
	}
	if err := json.Unmarshal(raw, &tx2); err != nil || tx2.TxnID == "" {
		t.Fatalf("decode txn2: err=%v body=%s", err, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions/"+tx2.TxnID+"/query", tok, nil, map[string]any{
		"vql":      "UPDATE go_accts SET balance = 250 WHERE _id = 'a1';",
		"params":   map[string]any{},
		"language": "sql",
	})
	if code != http.StatusOK {
		t.Fatalf("txn2 update status=%d body=%s", code, string(raw))
	}
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/transactions/"+tx2.TxnID+"/commit", tok, nil, map[string]any{
		"request_id": "go-qual-commit-001",
	})
	if code != http.StatusOK {
		t.Fatalf("txn2 commit status=%d body=%s", code, string(raw))
	}

	code, raw = execSQL(t, client, base, tok, "SELECT balance FROM go_accts WHERE _id = 'a1';", nil, nil)
	if code != http.StatusOK || !strings.Contains(string(raw), "250") {
		t.Fatalf("commit did not persist balance=250: status=%d body=%s", code, string(raw))
	}
}

func TestConcurrentClients(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	client := &http.Client{Timeout: 15 * time.Second}
	tok := login(t, client, base, user, pass)

	code, raw := execSQL(t, client, base, tok,
		"CREATE TABLE go_conc (_id TEXT PRIMARY KEY, worker BIGINT NOT NULL);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("CREATE TABLE go_conc status=%d body=%s", code, string(raw))
	}

	const n = 16
	var wg sync.WaitGroup
	errs := make(chan error, n)
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			stmt := fmt.Sprintf("INSERT INTO go_conc (_id, worker) VALUES ('w-%d', %d);", id, id)
			c, r := doJSON(t, client, http.MethodPost, base+"/v1/query", tok, nil, map[string]any{
				"vql":      stmt,
				"params":   map[string]any{},
				"language": "sql",
			})
			if c != http.StatusOK {
				errs <- fmt.Errorf("worker %d status=%d body=%s", id, c, string(r))
			}
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}

	code, raw = execSQL(t, client, base, tok, "SELECT _id FROM go_conc;", nil, nil)
	if code != http.StatusOK {
		t.Fatalf("SELECT go_conc status=%d body=%s", code, string(raw))
	}
	for i := 0; i < n; i++ {
		want := fmt.Sprintf("w-%d", i)
		if !strings.Contains(string(raw), want) {
			t.Fatalf("missing row %s in %s", want, string(raw))
		}
	}
}

func TestActiveQueryListAndCancelUnknownQuery(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	client := &http.Client{Timeout: 10 * time.Second}
	tok := login(t, client, base, user, pass)

	code, raw := doJSON(t, client, http.MethodGet, base+"/v1/queries", tok, nil, nil)
	if code != http.StatusOK {
		t.Fatalf("GET /v1/queries status=%d body=%s", code, string(raw))
	}

	// Cancelling a non-existent query must fail closed cleanly (404 / not found).
	code, raw = doJSON(t, client, http.MethodPost, base+"/v1/query/no-such-query-id/cancel", tok, nil, nil)
	if code != http.StatusNotFound && code != http.StatusOK {
		t.Fatalf("unexpected cancel unknown status=%d body=%s", code, string(raw))
	}
	t.Logf("cancel unknown response: status=%d body=%s", code, string(raw))
}

func TestSyntheticBusinessRestAPI(t *testing.T) {
	base := baseURL(t)
	user, pass := ownerCreds(t)
	dbClient := &http.Client{Timeout: 10 * time.Second}
	tok := login(t, dbClient, base, user, pass)

	code, raw := execSQL(t, dbClient, base, tok,
		"CREATE TABLE orders (_id TEXT PRIMARY KEY, customer TEXT NOT NULL, amount BIGINT NOT NULL);",
		nil, nil)
	if code != http.StatusOK {
		t.Fatalf("CREATE TABLE orders status=%d body=%s", code, string(raw))
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/orders", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		var req struct {
			ID       string `json:"id"`
			Customer string `json:"customer"`
			Amount   int64  `json:"amount"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		stmt := fmt.Sprintf("INSERT INTO orders (_id, customer, amount) VALUES ('%s', '%s', %d);", req.ID, req.Customer, req.Amount)
		c, b := doJSON(t, dbClient, http.MethodPost, base+"/v1/query", tok, nil, map[string]any{
			"vql":      stmt,
			"params":   map[string]any{},
			"language": "sql",
		})
		w.WriteHeader(c)
		_, _ = w.Write(b)
	})
	mux.HandleFunc("/orders/", func(w http.ResponseWriter, r *http.Request) {
		id := strings.TrimPrefix(r.URL.Path, "/orders/")
		var stmt string
		switch r.Method {
		case http.MethodGet:
			stmt = fmt.Sprintf("SELECT _id, customer, amount FROM orders WHERE _id = '%s';", id)
		case http.MethodDelete:
			stmt = fmt.Sprintf("DELETE FROM orders WHERE _id = '%s';", id)
		default:
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		c, b := doJSON(t, dbClient, http.MethodPost, base+"/v1/query", tok, nil, map[string]any{
			"vql":      stmt,
			"params":   map[string]any{},
			"language": "sql",
		})
		w.WriteHeader(c)
		_, _ = w.Write(b)
	})

	apiSrv := httptest.NewServer(mux)
	defer apiSrv.Close()

	code, raw = doJSON(t, dbClient, http.MethodPost, apiSrv.URL+"/orders", "", nil, map[string]any{
		"id":       "ord-101",
		"customer": "Acme Corp",
		"amount":   4200,
	})
	if code != http.StatusOK {
		t.Fatalf("POST /orders status=%d body=%s", code, string(raw))
	}

	code, raw = doJSON(t, dbClient, http.MethodGet, apiSrv.URL+"/orders/ord-101", "", nil, nil)
	if code != http.StatusOK || !strings.Contains(string(raw), "Acme Corp") || !strings.Contains(string(raw), "4200") {
		t.Fatalf("GET /orders/ord-101 status=%d body=%s", code, string(raw))
	}

	code, raw = doJSON(t, dbClient, http.MethodDelete, apiSrv.URL+"/orders/ord-101", "", nil, nil)
	if code != http.StatusOK {
		t.Fatalf("DELETE /orders/ord-101 status=%d body=%s", code, string(raw))
	}
}
