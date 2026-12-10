// Package vartadb provides a TLS-first Go client connector for the VartaDB `/v1` HTTP JSON API.
package vartadb

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"
)

// QueryLanguage identifies a supported VartaDB query dialect.
type QueryLanguage string

const (
	LanguageVartaQL QueryLanguage = "vartaql"
	LanguageSQL     QueryLanguage = "sql"
)

// VartaError represents a structured error returned by VartaDB or the client transport layer.
type VartaError struct {
	Code      string `json:"code"`
	Message   string `json:"message"`
	RequestID string `json:"request_id,omitempty"`
	Status    int    `json:"-"`
}

func (e *VartaError) Error() string {
	if e.RequestID != "" {
		return fmt.Sprintf("VartaError(%s): %s (req=%s)", e.Code, e.Message, e.RequestID)
	}
	return fmt.Sprintf("VartaError(%s): %s", e.Code, e.Message)
}

// StatusResponse represents `/v1/health` and `/v1/ready` payloads.
type StatusResponse struct {
	Status  string `json:"status"`
	Version string `json:"version"`
}

// LoginResponse represents `/v1/auth/login` output.
type LoginResponse struct {
	Token    string `json:"token"`
	Username string `json:"username"`
}

// CapabilitiesResponse represents `/v1/capabilities` output.
type CapabilitiesResponse struct {
	APIVersion         string          `json:"api_version"`
	EngineVersion      string          `json:"engine_version"`
	Languages          []QueryLanguage `json:"languages"`
	CatalogDiscovery   bool            `json:"catalog_discovery"`
	Metrics            bool            `json:"metrics"`
	CdcStream          bool            `json:"cdc_stream"`
	MaxResultRows      int             `json:"max_result_rows"`
	AdminUsersList     bool            `json:"admin_users_list"`
	AdminAuditRead     bool            `json:"admin_audit_read"`
	AdminBackupRestore bool            `json:"admin_backup_restore"`
	QueryContracts     bool            `json:"query_contracts"`
	GuardedMutations   bool            `json:"guarded_mutations"`
	DropCollection     bool            `json:"drop_collection"`
	MultiDatabase      bool            `json:"multi_database"`
}

// QueryResponse represents a unified `/v1/query` or `/v1/transactions/{id}/query` output.
type QueryResponse struct {
	Kind      string           `json:"kind"`
	Rows      []map[string]any `json:"rows,omitempty"`
	TotalRows int              `json:"total_rows,omitempty"`
	Affected  int              `json:"affected,omitempty"`
	Plan      string           `json:"plan,omitempty"`
}

// CdcEvent represents a single committed change event.
type CdcEvent struct {
	Seq        uint64         `json:"seq"`
	Collection string         `json:"collection"`
	ID         string         `json:"id"`
	Op         string         `json:"op"`
	Doc        map[string]any `json:"doc,omitempty"`
}

// CdcResponse represents `/v1/cdc` output.
type CdcResponse struct {
	Events    []CdcEvent `json:"events"`
	LatestSeq uint64     `json:"latest_seq"`
}

// DatabaseInfo describes a logical database managed by `varta-server`.
type DatabaseInfo struct {
	Name            string `json:"name"`
	IsDefault       bool   `json:"is_default"`
	CollectionCount int    `json:"collection_count"`
	CommitSeq       uint64 `json:"commit_seq"`
	Ready           bool   `json:"ready"`
}

// ClientOption customizes a VartaDB Client.
type ClientOption func(*clientConfig) error

type clientConfig struct {
	caCertFile string
	timeout    time.Duration
	database   string
	httpClient *http.Client
}

// WithCACertFile configures a custom PEM CA certificate file for TLS verification.
func WithCACertFile(path string) ClientOption {
	return func(c *clientConfig) error {
		c.caCertFile = path
		return nil
	}
}

// WithTimeout configures the default HTTP request timeout (defaults to 30s).
func WithTimeout(timeout time.Duration) ClientOption {
	return func(c *clientConfig) error {
		if timeout <= 0 {
			return errors.New("timeout must be positive")
		}
		c.timeout = timeout
		return nil
	}
}

// WithDatabase scopes all client requests to the named database via `X-Varta-Database`.
func WithDatabase(name string) ClientOption {
	return func(c *clientConfig) error {
		c.database = strings.TrimSpace(name)
		return nil
	}
}

// WithHTTPClient injects a preconfigured *http.Client (useful for tests).
func WithHTTPClient(hc *http.Client) ClientOption {
	return func(c *clientConfig) error {
		c.httpClient = hc
		return nil
	}
}

// Client is a concurrency-safe TLS-first connector for the VartaDB `/v1` API.
type Client struct {
	baseURL    string
	httpClient *http.Client

	mu       sync.RWMutex
	token    string
	database string
}

// NewClient creates a new VartaDB client enforcing TLS 1.3 minimum when building the transport.
func NewClient(baseURL string, opts ...ClientOption) (*Client, error) {
	cfg := clientConfig{timeout: 30 * time.Second}
	for _, opt := range opts {
		if err := opt(&cfg); err != nil {
			return nil, err
		}
	}

	trimmedURL := strings.TrimRight(strings.TrimSpace(baseURL), "/")
	if trimmedURL == "" {
		return nil, errors.New("baseURL cannot be empty")
	}

	hc := cfg.httpClient
	if hc == nil {
		tlsCfg := &tls.Config{
			MinVersion: tls.VersionTLS13,
		}
		if cfg.caCertFile != "" {
			pemBytes, err := os.ReadFile(cfg.caCertFile)
			if err != nil {
				return nil, fmt.Errorf("read CA certificate %q: %w", cfg.caCertFile, err)
			}
			pool := x509.NewCertPool()
			if !pool.AppendCertsFromPEM(pemBytes) {
				return nil, fmt.Errorf("no valid PEM certificates found in %q", cfg.caCertFile)
			}
			tlsCfg.RootCAs = pool
		}
		hc = &http.Client{
			Timeout: cfg.timeout,
			Transport: &http.Transport{
				TLSClientConfig:     tlsCfg,
				MaxIdleConns:        32,
				IdleConnTimeout:     60 * time.Second,
				TLSHandshakeTimeout: 10 * time.Second,
			},
		}
	}

	return &Client{
		baseURL:    trimmedURL,
		httpClient: hc,
		database:   cfg.database,
	}, nil
}

// SetDatabase updates the active `X-Varta-Database` header sent with subsequent requests.
func (c *Client) SetDatabase(name string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.database = strings.TrimSpace(name)
}

// Token returns the current bearer session token if logged in.
func (c *Client) Token() string {
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.token
}

func (c *Client) request(
	ctx context.Context,
	method string,
	path string,
	reqBody any,
	out any,
	auth bool,
) (string, error) {
	var bodyReader io.Reader
	if reqBody != nil {
		encoded, err := json.Marshal(reqBody)
		if err != nil {
			return "", &VartaError{Code: "INVALID_QUERY", Message: fmt.Sprintf("marshal request: %v", err)}
		}
		bodyReader = bytes.NewReader(encoded)
	}

	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, bodyReader)
	if err != nil {
		return "", &VartaError{Code: "INVALID_QUERY", Message: fmt.Sprintf("build request: %v", err)}
	}
	req.Header.Set("Accept", "application/json")
	if reqBody != nil {
		req.Header.Set("Content-Type", "application/json")
	}

	c.mu.RLock()
	token := c.token
	database := c.database
	c.mu.RUnlock()

	if auth {
		if token == "" {
			return "", &VartaError{Code: "UNAUTHENTICATED", Message: "client is not logged in"}
		}
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if database != "" && database != "default" {
		req.Header.Set("X-Varta-Database", database)
	}

	resp, err := c.httpClient.Do(req)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
			return "", &VartaError{Code: "DEADLINE_EXCEEDED", Message: fmt.Sprintf("request timed out or cancelled: %v", err)}
		}
		var netErr net.Error
		if errors.As(err, &netErr) && netErr.Timeout() {
			return "", &VartaError{Code: "DEADLINE_EXCEEDED", Message: fmt.Sprintf("request timed out: %v", err)}
		}
		return "", &VartaError{Code: "STORAGE_ERROR", Message: fmt.Sprintf("transport error: %v", err)}
	}
	defer resp.Body.Close()

	raw, err := io.ReadAll(io.LimitReader(resp.Body, 16*1024*1024))
	if err != nil {
		return "", &VartaError{Code: "STORAGE_ERROR", Message: fmt.Sprintf("read response: %v", err), Status: resp.StatusCode}
	}

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		var verr VartaError
		if jsonErr := json.Unmarshal(raw, &verr); jsonErr == nil && verr.Code != "" {
			verr.Status = resp.StatusCode
			return "", &verr
		}
		return "", &VartaError{Code: "INTERNAL", Message: string(raw), Status: resp.StatusCode}
	}

	if out != nil && len(raw) > 0 {
		if err := json.Unmarshal(raw, out); err != nil {
			return "", &VartaError{Code: "INTERNAL", Message: fmt.Sprintf("decode response: %v", err), Status: resp.StatusCode}
		}
	}
	return string(raw), nil
}

func validateLanguage(lang QueryLanguage) (QueryLanguage, error) {
	if lang == "" {
		return LanguageVartaQL, nil
	}
	if lang != LanguageVartaQL && lang != LanguageSQL {
		return "", &VartaError{Code: "INVALID_QUERY", Message: fmt.Sprintf("unsupported language %q", lang)}
	}
	return lang, nil
}

// Health queries `/v1/health` without authentication.
func (c *Client) Health(ctx context.Context) (*StatusResponse, error) {
	var out StatusResponse
	_, err := c.request(ctx, http.MethodGet, "/v1/health", nil, &out, false)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// Ready queries `/v1/ready` without authentication.
func (c *Client) Ready(ctx context.Context) (*StatusResponse, error) {
	var out StatusResponse
	_, err := c.request(ctx, http.MethodGet, "/v1/ready", nil, &out, false)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// Metrics fetches Prometheus text metrics from `/v1/metrics`.
func (c *Client) Metrics(ctx context.Context) (string, error) {
	return c.request(ctx, http.MethodGet, "/v1/metrics", nil, nil, false)
}

// Capabilities inspects the server's advertised `/v1/capabilities`.
func (c *Client) Capabilities(ctx context.Context) (*CapabilitiesResponse, error) {
	var out CapabilitiesResponse
	_, err := c.request(ctx, http.MethodGet, "/v1/capabilities", nil, &out, false)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// Login authenticates with username/password and retains the session bearer token.
func (c *Client) Login(ctx context.Context, username, password string) (*LoginResponse, error) {
	var out LoginResponse
	_, err := c.request(ctx, http.MethodPost, "/v1/auth/login", map[string]string{
		"username": username,
		"password": password,
	}, &out, false)
	if err != nil {
		return nil, err
	}
	c.mu.Lock()
	c.token = out.Token
	c.mu.Unlock()
	return &out, nil
}

// Logout revokes the server session token and clears local credentials.
func (c *Client) Logout(ctx context.Context) error {
	_, err := c.request(ctx, http.MethodPost, "/v1/auth/logout", nil, nil, true)
	if err != nil {
		return err
	}
	c.mu.Lock()
	c.token = ""
	c.mu.Unlock()
	return nil
}

// Query executes a single VartaQL or SQL statement with optional bound parameters.
func (c *Client) Query(
	ctx context.Context,
	statement string,
	params map[string]any,
	language QueryLanguage,
) (*QueryResponse, error) {
	lang, err := validateLanguage(language)
	if err != nil {
		return nil, err
	}
	if params == nil {
		params = map[string]any{}
	}
	var out QueryResponse
	_, err = c.request(ctx, http.MethodPost, "/v1/query", map[string]any{
		"vql":      statement,
		"params":   params,
		"language": lang,
	}, &out, true)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// Transaction represents an active server-side session transaction.
type Transaction struct {
	client *Client
	id     string
	closed bool
}

// BeginTransaction starts a new MVCC transaction bound to the current authenticated session.
func (c *Client) BeginTransaction(ctx context.Context) (*Transaction, error) {
	var out struct {
		TransactionID string `json:"transaction_id"`
	}
	_, err := c.request(ctx, http.MethodPost, "/v1/transactions", nil, &out, true)
	if err != nil {
		return nil, err
	}
	return &Transaction{client: c, id: out.TransactionID}, nil
}

// ID returns the server transaction identifier.
func (t *Transaction) ID() string {
	return t.id
}

// Query executes a statement inside this transaction.
func (t *Transaction) Query(
	ctx context.Context,
	statement string,
	params map[string]any,
	language QueryLanguage,
) (*QueryResponse, error) {
	lang, err := validateLanguage(language)
	if err != nil {
		return nil, err
	}
	if params == nil {
		params = map[string]any{}
	}
	var out QueryResponse
	_, err = t.client.request(
		ctx,
		http.MethodPost,
		"/v1/transactions/"+url.PathEscape(t.id)+"/query",
		map[string]any{
			"vql":      statement,
			"params":   params,
			"language": lang,
		},
		&out,
		true,
	)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// Commit durably commits the transaction, optionally binding a durable idempotency request ID.
func (t *Transaction) Commit(ctx context.Context, requestID string) (uint64, error) {
	body := map[string]any{}
	if requestID != "" {
		body["request_id"] = requestID
	}
	var out struct {
		CommitSeq uint64 `json:"commit_seq"`
	}
	_, err := t.client.request(
		ctx,
		http.MethodPost,
		"/v1/transactions/"+url.PathEscape(t.id)+"/commit",
		body,
		&out,
		true,
	)
	if err != nil {
		return 0, err
	}
	t.closed = true
	return out.CommitSeq, nil
}

// Rollback aborts the transaction cleanly.
func (t *Transaction) Rollback(ctx context.Context) error {
	if t.closed {
		return nil
	}
	_, err := t.client.request(
		ctx,
		http.MethodPost,
		"/v1/transactions/"+url.PathEscape(t.id)+"/rollback",
		nil,
		nil,
		true,
	)
	if err == nil {
		t.closed = true
	}
	return err
}

// LookupRequestID checks whether a durable idempotent request ID has committed.
func (c *Client) LookupRequestID(ctx context.Context, requestID string) (*uint64, error) {
	var out struct {
		CommitSeq *uint64 `json:"commit_seq"`
	}
	_, err := c.request(
		ctx,
		http.MethodGet,
		"/v1/idempotency/"+url.PathEscape(requestID),
		nil,
		&out,
		true,
	)
	if err != nil {
		return nil, err
	}
	return out.CommitSeq, nil
}

// CdcSince fetches committed Change Data Capture events after `afterSeq`.
func (c *Client) CdcSince(ctx context.Context, afterSeq uint64, limit int) (*CdcResponse, error) {
	var out CdcResponse
	path := "/v1/cdc?after_seq=" + strconv.FormatUint(afterSeq, 10) + "&limit=" + strconv.Itoa(limit)
	_, err := c.request(ctx, http.MethodGet, path, nil, &out, true)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// ListDatabases lists logical databases accessible to the caller.
func (c *Client) ListDatabases(ctx context.Context) ([]DatabaseInfo, error) {
	var out struct {
		Databases []DatabaseInfo `json:"databases"`
	}
	_, err := c.request(ctx, http.MethodGet, "/v1/databases", nil, &out, true)
	if err != nil {
		return nil, err
	}
	return out.Databases, nil
}

// CreateDatabase provisions an isolated database instance (requires Admin/Owner privileges).
func (c *Client) CreateDatabase(ctx context.Context, name string) (*DatabaseInfo, error) {
	var out DatabaseInfo
	_, err := c.request(ctx, http.MethodPost, "/v1/databases", map[string]string{"name": name}, &out, true)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// DeleteDatabase drops a non-default database (requires Admin/Owner privileges).
func (c *Client) DeleteDatabase(ctx context.Context, name string) error {
	_, err := c.request(ctx, http.MethodDelete, "/v1/databases/"+url.PathEscape(name), nil, nil, true)
	return err
}
