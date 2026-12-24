package live_apps_w64

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
	"gorm.io/driver/postgres"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

// CompatStatus classifies PostgreSQL compatibility honestly for each check.
type CompatStatus string

const (
	StatusImplemented        CompatStatus = "IMPLEMENTED"
	StatusPartiallySupported CompatStatus = "PARTIALLY_SUPPORTED"
	StatusUnsupported        CompatStatus = "UNSUPPORTED"
	StatusNotTested          CompatStatus = "NOT_TESTED"
)

// GapEntry captures a single workload assertion or PG parity probe result.
type GapEntry struct {
	Engine     string       `json:"engine"`
	WorkloadID int          `json:"workload_id"`
	Workload   string       `json:"workload"`
	Check      string       `json:"check"`
	Status     CompatStatus `json:"status"`
	SQLState   string       `json:"sqlstate,omitempty"`
	Detail     string       `json:"detail"`
	DurationMs int64        `json:"duration_ms"`
	Required   bool         `json:"required"`
}

// GapReport is emitted as structured JSON to stdout and GAP_REPORT_JSON_PATH.
type GapReport struct {
	Engine      string            `json:"engine"`
	GeneratedAt string            `json:"generated_at"`
	Phase       string            `json:"phase"`
	Counts      map[string]int    `json:"counts"`
	Entries     []GapEntry        `json:"entries"`
	Environment map[string]string `json:"environment"`
}

var (
	reportMu      sync.Mutex
	reportEntries []GapEntry
)

func targetEngine() string {
	e := strings.ToLower(strings.TrimSpace(os.Getenv("TARGET_ENGINE")))
	if e == "" {
		return "vartadb"
	}
	return e
}

func isVartaDB() bool {
	return targetEngine() == "vartadb"
}

func isPostgres() bool {
	return targetEngine() == "postgres"
}

func targetPhase() string {
	if os.Getenv("RUN_POST_RESTART") == "1" {
		return "phase2_post_restart"
	}
	return "phase1"
}

func targetPGAddr(t *testing.T) string {
	t.Helper()
	addr := strings.TrimSpace(os.Getenv("TARGET_PG_ADDR"))
	if addr == "" {
		t.Fatal("TARGET_PG_ADDR must be set")
	}
	return addr
}

func targetDB() string {
	if db := strings.TrimSpace(os.Getenv("TARGET_DB")); db != "" {
		return db
	}
	if isPostgres() {
		return "w64qual"
	}
	return "default"
}

func targetUser() string {
	if u := strings.TrimSpace(os.Getenv("TARGET_USER")); u != "" {
		return u
	}
	if isPostgres() {
		return "w64pg"
	}
	return "varta"
}

func targetPass(t *testing.T) string {
	t.Helper()
	p := os.Getenv("TARGET_PASSWORD")
	if p == "" {
		t.Fatal("TARGET_PASSWORD must be set")
	}
	return p
}

func targetViewerPass() string {
	if p := os.Getenv("TARGET_VIEWER_PASSWORD"); p != "" {
		return p
	}
	return "W64ViewerEph#2026!"
}

func targetPersistPass() string {
	if p := os.Getenv("TARGET_PERSIST_PASSWORD"); p != "" {
		return p
	}
	return "W64PersistEph#2026!"
}

func targetHTTPURL(t *testing.T) string {
	t.Helper()
	u := strings.TrimRight(strings.TrimSpace(os.Getenv("TARGET_HTTP_URL")), "/")
	if u == "" {
		t.Fatal("TARGET_HTTP_URL must be set when TARGET_ENGINE=vartadb")
	}
	return u
}

func sanitizeDetail(s string) string {
	clean := strings.ReplaceAll(strings.ReplaceAll(s, "\n", " | "), "\r", "")
	for _, envKey := range []string{"TARGET_PASSWORD", "TARGET_VIEWER_PASSWORD", "TARGET_PERSIST_PASSWORD"} {
		if secret := os.Getenv(envKey); secret != "" {
			clean = strings.ReplaceAll(clean, secret, "[REDACTED]")
		}
	}
	if len(clean) > 600 {
		clean = clean[:600] + "...(truncated)"
	}
	return clean
}

func recordEntry(t *testing.T, workloadID int, workload, check string, status CompatStatus, sqlstate, detail string, start time.Time, required bool) {
	t.Helper()
	entry := GapEntry{
		Engine:     targetEngine(),
		WorkloadID: workloadID,
		Workload:   workload,
		Check:      check,
		Status:     status,
		SQLState:   sqlstate,
		Detail:     sanitizeDetail(detail),
		DurationMs: time.Since(start).Milliseconds(),
		Required:   required,
	}
	reportMu.Lock()
	reportEntries = append(reportEntries, entry)
	reportMu.Unlock()
	t.Logf("[GAP] engine=%s w=%d check=%s status=%s sqlstate=%s required=%t detail=%s",
		entry.Engine, entry.WorkloadID, entry.Check, entry.Status, entry.SQLState, entry.Required, entry.Detail)
}

func passReq(t *testing.T, workloadID int, workload, check, detail string, start time.Time) {
	t.Helper()
	recordEntry(t, workloadID, workload, check, StatusImplemented, "", detail, start, true)
}

func failReq(t *testing.T, workloadID int, workload, check string, status CompatStatus, sqlstate, detail string, start time.Time) {
	t.Helper()
	recordEntry(t, workloadID, workload, check, status, sqlstate, detail, start, true)
	t.Errorf("[FAIL] engine=%s w=%d %s.%s (%s, sqlstate=%s): %s",
		targetEngine(), workloadID, workload, check, status, sqlstate, sanitizeDetail(detail))
}

func recordProbe(t *testing.T, workloadID int, workload, check string, status CompatStatus, sqlstate, detail string, start time.Time) {
	t.Helper()
	recordEntry(t, workloadID, workload, check, status, sqlstate, detail, start, false)
	if isPostgres() && status != StatusImplemented && status != StatusNotTested {
		t.Errorf("[PG16 BASELINE FAIL] w=%d %s.%s (%s, sqlstate=%s): %s",
			workloadID, workload, check, status, sqlstate, sanitizeDetail(detail))
	}
}

func TestMain(m *testing.M) {
	code := m.Run()
	reportMu.Lock()
	entries := make([]GapEntry, len(reportEntries))
	copy(entries, reportEntries)
	reportMu.Unlock()

	counts := map[string]int{
		string(StatusImplemented):        0,
		string(StatusPartiallySupported): 0,
		string(StatusUnsupported):        0,
		string(StatusNotTested):          0,
	}
	for _, e := range entries {
		counts[string(e.Status)]++
	}
	report := GapReport{
		Engine:      targetEngine(),
		GeneratedAt: time.Now().UTC().Format(time.RFC3339),
		Phase:       targetPhase(),
		Counts:      counts,
		Entries:     entries,
		Environment: map[string]string{
			"database": targetDB(),
			"user":     targetUser(),
		},
	}
	payload, err := json.MarshalIndent(report, "", "  ")
	if err != nil {
		fmt.Fprintf(os.Stderr, "failed to marshal gap report: %v\n", err)
		os.Exit(1)
	}
	fmt.Printf("\n=== W64 LIVE APPS GAP REPORT BEGIN (%s / %s) ===\n%s\n=== W64 LIVE APPS GAP REPORT END ===\n",
		report.Engine, report.Phase, string(payload))
	if outPath := strings.TrimSpace(os.Getenv("GAP_REPORT_JSON_PATH")); outPath != "" {
		if werr := os.WriteFile(outPath, append(payload, '\n'), 0o644); werr != nil {
			fmt.Fprintf(os.Stderr, "failed to write GAP_REPORT_JSON_PATH=%s: %v\n", outPath, werr)
			os.Exit(1)
		}
	}
	os.Exit(code)
}

func pgDSNFor(addr, dbName, user, password, extraQuery string) string {
	q := "sslmode=disable"
	if extraQuery != "" {
		q += "&" + extraQuery
	}
	return fmt.Sprintf("postgres://%s:%s@%s/%s?%s",
		url.QueryEscape(user), url.QueryEscape(password), addr, url.PathEscape(dbName), q)
}

func pgDSN(t *testing.T, extraQuery string) string {
	t.Helper()
	return pgDSNFor(targetPGAddr(t), targetDB(), targetUser(), targetPass(t), extraQuery)
}

func openPool(t *testing.T, ctx context.Context, maxConns int32, extraQuery string) (*pgxpool.Pool, error) {
	t.Helper()
	cfg, err := pgxpool.ParseConfig(pgDSN(t, extraQuery))
	if err != nil {
		return nil, err
	}
	cfg.MaxConns = maxConns
	cfg.MinConns = 1
	return pgxpool.NewWithConfig(ctx, cfg)
}

func openGormMode(t *testing.T, simpleProtocol, prepareStmt bool, extraQuery string) (*gorm.DB, error) {
	t.Helper()
	cfg := &gorm.Config{
		PrepareStmt: prepareStmt,
		Logger:      logger.Default.LogMode(logger.Silent),
	}
	return gorm.Open(postgres.New(postgres.Config{
		DSN:                  pgDSN(t, extraQuery),
		PreferSimpleProtocol: simpleProtocol,
	}), cfg)
}

func closeGorm(db *gorm.DB) {
	if db == nil {
		return
	}
	if sqlDB, err := db.DB(); err == nil {
		_ = sqlDB.Close()
	}
}

func pgErrCode(err error) string {
	var pgErr *pgconn.PgError
	if errors.As(err, &pgErr) {
		return pgErr.Code
	}
	return ""
}

func pgErrSummary(err error) string {
	if err == nil {
		return "nil"
	}
	var pgErr *pgconn.PgError
	if errors.As(err, &pgErr) {
		return fmt.Sprintf("SQLSTATE=%s severity=%s message=%q", pgErr.Code, pgErr.Severity, pgErr.Message)
	}
	return err.Error()
}

func isUnsupportedSQLState(code string) bool {
	switch code {
	case "0A000", "42601", "42000", "42704":
		return true
	default:
		return false
	}
}

func retryOnSerialization(maxAttempts int, fn func() error) (int, error) {
	retries := 0
	for attempt := 0; attempt < maxAttempts; attempt++ {
		err := fn()
		if err == nil {
			return retries, nil
		}
		if pgErrCode(err) == "40001" && attempt+1 < maxAttempts {
			retries++
			time.Sleep(time.Duration(attempt+1) * 5 * time.Millisecond)
			continue
		}
		return retries, err
	}
	return retries, fmt.Errorf("exceeded %d serialization retry attempts", maxAttempts)
}

func execDropAndCreate(t *testing.T, ctx context.Context, pool *pgxpool.Pool, dropSQLs, createSQLs []string) error {
	t.Helper()
	for _, s := range dropSQLs {
		_, _ = pool.Exec(ctx, s)
	}
	for _, s := range createSQLs {
		if _, err := pool.Exec(ctx, s); err != nil {
			return fmt.Errorf("ddl %q failed: %w", s, err)
		}
	}
	return nil
}

func httpJSON(t *testing.T, method, targetURL, token string, body any) (int, []byte) {
	t.Helper()
	var r io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("marshal: %v", err)
		}
		r = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(context.Background(), method, targetURL, r)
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
		t.Fatalf("%s %s: %v", method, targetURL, err)
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(resp.Body)
	return resp.StatusCode, raw
}

func httpLogin(t *testing.T, base, user, pass string) string {
	t.Helper()
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/auth/login", "", map[string]string{
		"username": user,
		"password": pass,
	})
	if code != http.StatusOK {
		t.Fatalf("http login(%s) status=%d body=%s", user, code, sanitizeDetail(string(raw)))
	}
	var out struct {
		Token string `json:"token"`
	}
	if err := json.Unmarshal(raw, &out); err != nil || out.Token == "" {
		t.Fatalf("decode login: err=%v body=%s", err, sanitizeDetail(string(raw)))
	}
	return out.Token
}

func httpCreateUser(t *testing.T, base, adminToken, username, password string, grants map[string][]string) (int, string) {
	t.Helper()
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/admin/users", adminToken, map[string]any{
		"username": username,
		"password": password,
		"grants":   grants,
	})
	return code, sanitizeDetail(string(raw))
}

func httpDisableUser(t *testing.T, base, adminToken, username string) (int, string) {
	t.Helper()
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/admin/users/"+url.PathEscape(username)+"/disable", adminToken, map[string]any{})
	return code, sanitizeDetail(string(raw))
}
