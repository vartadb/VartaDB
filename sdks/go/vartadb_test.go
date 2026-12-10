package vartadb

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

func TestClientPositiveAndNegativeFlow(t *testing.T) {
	var lastDBHeader string
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		lastDBHeader = r.Header.Get("X-Varta-Database")
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/health":
			_ = json.NewEncoder(w).Encode(StatusResponse{Status: "ok", Version: "0.1.0"})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/auth/login":
			_ = json.NewEncoder(w).Encode(LoginResponse{Token: "tok-123", Username: "admin"})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/query":
			if r.Header.Get("Authorization") != "Bearer tok-123" {
				w.WriteHeader(http.StatusUnauthorized)
				_ = json.NewEncoder(w).Encode(VartaError{Code: "UNAUTHENTICATED", Message: "missing token", RequestID: "r1"})
				return
			}
			var body struct {
				Language QueryLanguage  `json:"language"`
				Params   map[string]any `json:"params"`
			}
			_ = json.NewDecoder(r.Body).Decode(&body)
			_ = json.NewEncoder(w).Encode(QueryResponse{
				Kind:      "rows",
				Rows:      []map[string]any{{"lang": string(body.Language), "min": body.Params["min"]}},
				TotalRows: 1,
			})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/transactions":
			_ = json.NewEncoder(w).Encode(map[string]string{"transaction_id": "tx-9"})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/transactions/tx-9/commit":
			_ = json.NewEncoder(w).Encode(map[string]uint64{"commit_seq": 42})
		case r.Method == http.MethodGet && r.URL.Path == "/v1/databases":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"databases": []DatabaseInfo{{Name: "default", IsDefault: true, Ready: true}},
			})
		case r.Method == http.MethodGet && r.URL.Path == "/v1/cdc":
			_ = json.NewEncoder(w).Encode(CdcResponse{LatestSeq: 42})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/auth/logout":
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
			_ = json.NewEncoder(w).Encode(VartaError{Code: "NOT_FOUND", Message: "missing"})
		}
	}))
	defer srv.Close()

	client, err := NewClient(srv.URL, WithHTTPClient(srv.Client()), WithDatabase("analytics"))
	if err != nil {
		t.Fatalf("NewClient failed: %v", err)
	}
	ctx := context.Background()

	// Unauthenticated query must fail locally before hitting protected routes.
	if _, err := client.Query(ctx, "users.take(1)", nil, LanguageVartaQL); err == nil {
		t.Fatal("expected unauthenticated error")
	}

	h, err := client.Health(ctx)
	if err != nil || h.Status != "ok" {
		t.Fatalf("Health failed: %+v, err=%v", h, err)
	}

	if _, err := client.Login(ctx, "admin", "secret"); err != nil {
		t.Fatalf("Login failed: %v", err)
	}

	res, err := client.Query(ctx, "SELECT * FROM users WHERE age >= $1", map[string]any{"$1": 18}, LanguageSQL)
	if err != nil || res.TotalRows != 1 || lastDBHeader != "analytics" {
		t.Fatalf("SQL Query mismatch: res=%+v, err=%v, db=%q", res, err, lastDBHeader)
	}

	if _, err := client.Query(ctx, "bad", nil, QueryLanguage("cypher")); err == nil {
		t.Fatal("expected invalid language rejection")
	} else {
		var verr *VartaError
		if !errors.As(err, &verr) || verr.Code != "INVALID_QUERY" {
			t.Fatalf("unexpected error type: %v", err)
		}
	}

	tx, err := client.BeginTransaction(ctx)
	if err != nil || tx.ID() != "tx-9" {
		t.Fatalf("BeginTransaction failed: %v", err)
	}
	seq, err := tx.Commit(ctx, "req-go-1")
	if err != nil || seq != 42 {
		t.Fatalf("Commit failed: seq=%d, err=%v", seq, err)
	}

	dbs, err := client.ListDatabases(ctx)
	if err != nil || len(dbs) != 1 || dbs[0].Name != "default" {
		t.Fatalf("ListDatabases failed: %+v, err=%v", dbs, err)
	}

	if err := client.Logout(ctx); err != nil {
		t.Fatalf("Logout failed: %v", err)
	}
}

func TestDeadlineExceededMapping(t *testing.T) {
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(150 * time.Millisecond)
		w.WriteHeader(http.StatusOK)
	}))
	defer srv.Close()

	client, err := NewClient(srv.URL, WithHTTPClient(srv.Client()))
	if err != nil {
		t.Fatalf("NewClient failed: %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()

	_, err = client.Health(ctx)
	var verr *VartaError
	if !errors.As(err, &verr) || verr.Code != "DEADLINE_EXCEEDED" {
		t.Fatalf("expected DEADLINE_EXCEEDED, got %v", err)
	}
}
