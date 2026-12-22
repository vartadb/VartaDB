package go_w60_qual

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

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
	"gorm.io/driver/postgres"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type resultRecord struct {
	Name   string
	Status string // PASS, FAIL, GAP
	Detail string
}

var (
	resultsMu sync.Mutex
	results   []resultRecord
)

func pass(t *testing.T, name, detail string) {
	t.Helper()
	record(t, name, "PASS", detail)
}

func fail(t *testing.T, name, detail string) {
	t.Helper()
	record(t, name, "FAIL", detail)
	t.Errorf("[STRICT FAIL] %s: %s", name, detail)
}

func record(t *testing.T, name, status, detail string) {
	t.Helper()
	clean := strings.ReplaceAll(strings.ReplaceAll(detail, "\n", " | "), "\r", "")
	resultsMu.Lock()
	results = append(results, resultRecord{Name: name, Status: status, Detail: clean})
	resultsMu.Unlock()
	t.Logf("[RESULT] test=%s status=%s detail=%s", name, status, clean)
}

func TestMain(m *testing.M) {
	code := m.Run()
	resultsMu.Lock()
	lines := make([]string, 0, len(results)+1)
	lines = append(lines, "TEST\tSTATUS\tDETAIL")
	passed, failed := 0, 0
	for _, r := range results {
		lines = append(lines, fmt.Sprintf("%s\t%s\t%s", r.Name, r.Status, r.Detail))
		if r.Status == "PASS" {
			passed++
		} else {
			failed++
		}
	}
	resultsMu.Unlock()
	out := strings.Join(lines, "\n") + "\n"
	fmt.Printf("\n=== WAVE 60 STRICT COMPAT SUMMARY (PASS=%d FAIL/GAP=%d) ===\n%s", passed, failed, out)
	if summaryPath := os.Getenv("VARTADB_SUMMARY_PATH"); summaryPath != "" {
		_ = os.WriteFile(summaryPath, []byte(out), 0o644)
	}
	os.Exit(code)
}

func httpBase(t *testing.T) string {
	t.Helper()
	u := os.Getenv("VARTADB_HTTP_URL")
	if u == "" {
		t.Fatal("VARTADB_HTTP_URL must be set")
	}
	return strings.TrimRight(u, "/")
}

func pgAddr(t *testing.T) string {
	t.Helper()
	addr := os.Getenv("VARTADB_PG_ADDR")
	if addr == "" {
		t.Fatal("VARTADB_PG_ADDR must be set")
	}
	return addr
}

func ownerUser() string {
	if u := os.Getenv("VARTADB_USER"); u != "" {
		return u
	}
	return "varta"
}

func ownerPass(t *testing.T) string {
	t.Helper()
	p := os.Getenv("VARTADB_PASSWORD")
	if p == "" {
		t.Fatal("VARTADB_PASSWORD must be set")
	}
	return p
}

func viewerPass(t *testing.T) string {
	t.Helper()
	p := os.Getenv("VARTADB_VIEWER_PASSWORD")
	if p == "" {
		return "ViewerQualPass#2026!"
	}
	return p
}

func pgDSNFor(addr, user, password, extraQuery string) string {
	q := "sslmode=disable"
	if extraQuery != "" {
		q += "&" + extraQuery
	}
	return fmt.Sprintf("postgres://%s:%s@%s/default?%s",
		url.QueryEscape(user), url.QueryEscape(password), addr, q)
}

func pgDSN(t *testing.T, password string) string {
	t.Helper()
	return pgDSNFor(pgAddr(t), ownerUser(), password, "")
}

func pgDSNMode(t *testing.T, password, execMode string) string {
	t.Helper()
	extra := ""
	if execMode != "" {
		extra = "default_query_exec_mode=" + execMode
	}
	return pgDSNFor(pgAddr(t), ownerUser(), password, extra)
}

func openGormMode(t *testing.T, simpleProtocol, prepareStmt bool, extraQuery string) (*gorm.DB, error) {
	t.Helper()
	cfg := &gorm.Config{
		PrepareStmt: prepareStmt,
		Logger:      logger.Default.LogMode(logger.Silent),
	}
	return gorm.Open(postgres.New(postgres.Config{
		DSN:                  pgDSNFor(pgAddr(t), ownerUser(), ownerPass(t), extraQuery),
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
		t.Fatalf("http login(%s) status=%d body=%s", user, code, string(raw))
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

func httpMustExec(t *testing.T, base, token, sql string) {
	t.Helper()
	code, raw := httpExec(t, base, token, sql)
	if code != http.StatusOK {
		t.Fatalf("HTTP SQL failed: %s => status=%d body=%s", sql, code, string(raw))
	}
}

// --- Models ---

type TypedItem struct {
	ID        string    `gorm:"primaryKey;column:_id"`
	Name      string    `gorm:"column:name;not null"`
	Qty       int64     `gorm:"column:qty;not null"`
	Active    bool      `gorm:"column:active;not null"`
	Score     float64   `gorm:"column:score;not null"`
	CreatedAt time.Time `gorm:"column:created_at;not null"`
	table     string    `gorm:"-"`
}

func (i TypedItem) TableName() string {
	if i.table != "" {
		return i.table
	}
	return "w60_typed_items"
}

type AutoMigWidget struct {
	ID    string `gorm:"primaryKey;column:_id"`
	Title string `gorm:"column:title;not null"`
	Count int64  `gorm:"column:count;not null"`
}

func (AutoMigWidget) TableName() string { return "w60_automig_widgets" }

type AutoPKExt struct {
	ID   int64  `gorm:"primaryKey;autoIncrement;column:id"`
	Name string `gorm:"column:name;not null"`
}

func (AutoPKExt) TableName() string { return "w60_autopk_ext" }

type AutoPKPrep struct {
	ID   int64  `gorm:"primaryKey;autoIncrement;column:id"`
	Name string `gorm:"column:name;not null"`
}

func (AutoPKPrep) TableName() string { return "w60_autopk_prep" }

type AutoPKSimple struct {
	ID   int64  `gorm:"primaryKey;autoIncrement;column:id"`
	Name string `gorm:"column:name;not null"`
}

func (AutoPKSimple) TableName() string { return "w60_autopk_simple" }

type AutoPKExec struct {
	ID   int64  `gorm:"primaryKey;autoIncrement;column:id"`
	Name string `gorm:"column:name;not null"`
}

func (AutoPKExec) TableName() string { return "w60_autopk_exec" }

type AssocOrg struct {
	ID      string        `gorm:"primaryKey;column:_id"`
	OrgName string        `gorm:"column:org_name;not null"`
	Members []AssocMember `gorm:"foreignKey:OrgID;references:ID"`
}

func (AssocOrg) TableName() string { return "w60_orgs" }

type AssocMember struct {
	ID         string `gorm:"primaryKey;column:_id"`
	OrgID      string `gorm:"column:org_id;not null"`
	MemberName string `gorm:"column:member_name;not null"`
	Role       string `gorm:"column:role;not null"`
}

func (AssocMember) TableName() string { return "w60_members" }

type CounterRow struct {
	ID  string `gorm:"primaryKey;column:_id"`
	Val int64  `gorm:"column:val;not null"`
}

func (CounterRow) TableName() string { return "w60_counters" }

type PoolItem struct {
	ID     string `gorm:"primaryKey;column:_id"`
	Worker int64  `gorm:"column:worker;not null"`
	Val    int64  `gorm:"column:val;not null"`
}

func (PoolItem) TableName() string { return "w60_pool_items" }

// Workload 1: Digital Signage
type DSPlaylist struct {
	ID          string `gorm:"primaryKey;column:_id"`
	Title       string `gorm:"column:title;not null"`
	DurationSec int64  `gorm:"column:duration_sec;not null"`
	ItemCount   int64  `gorm:"column:item_count;not null"`
	Active      bool   `gorm:"column:active;not null"`
}

func (DSPlaylist) TableName() string { return "ds_playlists" }

type DSDevice struct {
	ID                string `gorm:"primaryKey;column:_id"`
	DeviceName        string `gorm:"column:device_name;not null"`
	Location          string `gorm:"column:location;not null"`
	Status            string `gorm:"column:status;not null"`
	CurrentPlaylistID string `gorm:"column:current_playlist_id;not null"`
	LastHeartbeat     int64  `gorm:"column:last_heartbeat;not null"`
	AppVersion        string `gorm:"column:app_version;not null"`
}

func (DSDevice) TableName() string { return "ds_devices" }

type DSSchedule struct {
	ID         string `gorm:"primaryKey;column:_id"`
	DeviceID   string `gorm:"column:device_id;not null"`
	PlaylistID string `gorm:"column:playlist_id;not null"`
	StartHour  int64  `gorm:"column:start_hour;not null"`
	EndHour    int64  `gorm:"column:end_hour;not null"`
	Priority   int64  `gorm:"column:priority;not null"`
	Enabled    bool   `gorm:"column:enabled;not null"`
}

func (DSSchedule) TableName() string { return "ds_schedules" }

// Workload 2: Social Platform
type SPUser struct {
	ID          string `gorm:"primaryKey;column:_id"`
	Handle      string `gorm:"column:handle;not null"`
	DisplayName string `gorm:"column:display_name;not null"`
	Bio         string `gorm:"column:bio;not null"`
	Verified    bool   `gorm:"column:verified;not null"`
	CreatedAt   int64  `gorm:"column:created_at;not null"`
}

func (SPUser) TableName() string { return "sp_users" }

type SPPost struct {
	ID           string `gorm:"primaryKey;column:_id"`
	AuthorID     string `gorm:"column:author_id;not null"`
	Body         string `gorm:"column:body;not null"`
	LikeCount    int64  `gorm:"column:like_count;not null"`
	CommentCount int64  `gorm:"column:comment_count;not null"`
	Published    bool   `gorm:"column:published;not null"`
	CreatedAt    int64  `gorm:"column:created_at;not null"`
}

func (SPPost) TableName() string { return "sp_posts" }

type SPComment struct {
	ID        string `gorm:"primaryKey;column:_id"`
	PostID    string `gorm:"column:post_id;not null"`
	AuthorID  string `gorm:"column:author_id;not null"`
	Body      string `gorm:"column:body;not null"`
	CreatedAt int64  `gorm:"column:created_at;not null"`
}

func (SPComment) TableName() string { return "sp_comments" }

type SPLike struct {
	ID        string `gorm:"primaryKey;column:_id"`
	PostID    string `gorm:"column:post_id;not null"`
	UserID    string `gorm:"column:user_id;not null"`
	CreatedAt int64  `gorm:"column:created_at;not null"`
}

func (SPLike) TableName() string { return "sp_likes" }

// Workload 3: Ecommerce
type ECProduct struct {
	ID         string `gorm:"primaryKey;column:_id"`
	SKU        string `gorm:"column:sku;not null"`
	Name       string `gorm:"column:name;not null"`
	PriceCents int64  `gorm:"column:price_cents;not null"`
	Stock      int64  `gorm:"column:stock;not null"`
	Active     bool   `gorm:"column:active;not null"`
}

func (ECProduct) TableName() string { return "ec_products" }

type ECOrder struct {
	ID         int64  `gorm:"primaryKey;autoIncrement;column:id"`
	ProductID  string `gorm:"column:product_id;not null"`
	Qty        int64  `gorm:"column:qty;not null"`
	TotalCents int64  `gorm:"column:total_cents;not null"`
	Status     string `gorm:"column:status;not null"`
}

func (ECOrder) TableName() string { return "ec_orders" }

// Workload 4: Banking Ledger
type BKAccount struct {
	ID           string `gorm:"primaryKey;column:_id"`
	OwnerName    string `gorm:"column:owner_name;not null"`
	BalanceCents int64  `gorm:"column:balance_cents;not null"`
	Active       bool   `gorm:"column:active;not null"`
}

func (BKAccount) TableName() string { return "bk_accounts" }

type BKTransfer struct {
	ID          int64  `gorm:"primaryKey;autoIncrement;column:id"`
	FromAccount string `gorm:"column:from_account;not null"`
	ToAccount   string `gorm:"column:to_account;not null"`
	AmountCents int64  `gorm:"column:amount_cents;not null"`
	Memo        string `gorm:"column:memo;not null"`
}

func (BKTransfer) TableName() string { return "bk_transfers" }

// --- Test Group 1: Extended/Prepared/Simple/Exec Protocol Modes + Typed Struct CRUD + .Limit(10) ---

func TestW60_ProtocolModesAndTypedCRUD(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))

	modes := []struct {
		label      string
		table      string
		simple     bool
		prepare    bool
		extraQuery string
	}{
		{"Extended_CacheStatement_Default", "w60_typed_ext", false, false, ""},
		{"Extended_PrepareStmt_True", "w60_typed_prep", false, true, ""},
		{"SimpleProtocol_True", "w60_typed_simple", true, false, ""},
		{"Extended_ExecMode", "w60_typed_exec", false, false, "default_query_exec_mode=exec"},
	}

	now := time.Date(2026, 12, 21, 12, 30, 0, 0, time.UTC)
	for _, m := range modes {
		m := m
		t.Run(m.label, func(t *testing.T) {
			httpMustExec(t, base, tok, fmt.Sprintf(
				"CREATE TABLE %s (_id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT NOT NULL, active BOOLEAN NOT NULL, score DOUBLE PRECISION NOT NULL, created_at TIMESTAMP NOT NULL);",
				m.table,
			))
			db, err := openGormMode(t, m.simple, m.prepare, m.extraQuery)
			if err != nil {
				fail(t, "Protocol."+m.label+".Open", pgErrSummary(err))
				return
			}
			defer closeGorm(db)

			// 1. Typed struct Create (int64, bool, string, float64, time.Time)
			rec := TypedItem{ID: "id-1", Name: "Alpha", Qty: 10, Active: true, Score: 4.5, CreatedAt: now, table: m.table}
			if err := db.Table(m.table).Create(&rec).Error; err != nil {
				fail(t, "Protocol."+m.label+".Create", pgErrSummary(err))
				return
			}
			pass(t, "Protocol."+m.label+".Create", "typed struct Create (string/int64/bool/float64/time.Time) succeeded")

			// 2. First + round-trip field check including time.Time
			var got TypedItem
			if err := db.Table(m.table).Where("_id = ?", "id-1").First(&got).Error; err != nil {
				fail(t, "Protocol."+m.label+".First", pgErrSummary(err))
				return
			}
			if got.Name != "Alpha" || got.Qty != 10 || !got.Active || got.Score != 4.5 {
				fail(t, "Protocol."+m.label+".RoundTrip", fmt.Sprintf("scalar mismatch: got=%+v", got))
				return
			}
			if !got.CreatedAt.Equal(now) {
				fail(t, "Protocol."+m.label+".TimestampRoundTrip", fmt.Sprintf("sent=%s got=%s", now.Format(time.RFC3339Nano), got.CreatedAt.Format(time.RFC3339Nano)))
			} else {
				pass(t, "Protocol."+m.label+".TimestampRoundTrip", fmt.Sprintf("matched %s", got.CreatedAt.Format(time.RFC3339Nano)))
			}

			// 3. Updates
			if err := db.Table(m.table).Where("_id = ?", "id-1").Updates(map[string]any{
				"name":   "AlphaUpdated",
				"qty":    int64(42),
				"active": false,
				"score":  9.25,
			}).Error; err != nil {
				fail(t, "Protocol."+m.label+".Updates", pgErrSummary(err))
				return
			}
			var afterUpd TypedItem
			if err := db.Table(m.table).Where("_id = ?", "id-1").First(&afterUpd).Error; err != nil {
				fail(t, "Protocol."+m.label+".ReadAfterUpdates", pgErrSummary(err))
				return
			}
			if afterUpd.Name != "AlphaUpdated" || afterUpd.Qty != 42 || afterUpd.Active || afterUpd.Score != 9.25 {
				fail(t, "Protocol."+m.label+".UpdatesVerify", fmt.Sprintf("mismatch: got=%+v", afterUpd))
				return
			}
			pass(t, "Protocol."+m.label+".Updates", "Updates verified")

			// 4. .Limit(10) (parameterized LIMIT $1 in extended mode)
			for i := 2; i <= 5; i++ {
				extra := TypedItem{
					ID:        fmt.Sprintf("id-%d", i),
					Name:      fmt.Sprintf("Item-%d", i),
					Qty:       int64(i * 10),
					Active:    i%2 == 0,
					Score:     float64(i) + 0.5,
					CreatedAt: now.Add(time.Duration(i) * time.Minute),
					table:     m.table,
				}
				if err := db.Table(m.table).Create(&extra).Error; err != nil {
					fail(t, "Protocol."+m.label+".LimitSeed", pgErrSummary(err))
					return
				}
			}
			var limited []TypedItem
			if err := db.Table(m.table).Order("_id ASC").Limit(10).Find(&limited).Error; err != nil {
				fail(t, "Protocol."+m.label+".Limit10", pgErrSummary(err))
				return
			}
			if len(limited) != 5 {
				fail(t, "Protocol."+m.label+".Limit10", fmt.Sprintf("expected 5 rows, got %d", len(limited)))
				return
			}
			var limited2 []TypedItem
			if err := db.Table(m.table).Order("_id ASC").Limit(2).Find(&limited2).Error; err != nil {
				fail(t, "Protocol."+m.label+".Limit2", pgErrSummary(err))
				return
			}
			if len(limited2) != 2 {
				fail(t, "Protocol."+m.label+".Limit2", fmt.Sprintf("expected 2 rows, got %d", len(limited2)))
				return
			}
			pass(t, "Protocol."+m.label+".Limit10", fmt.Sprintf("Limit(10)->%d Limit(2)->%d", len(limited), len(limited2)))

			// 5. Count
			var cnt int64
			if err := db.Table(m.table).Count(&cnt).Error; err != nil {
				fail(t, "Protocol."+m.label+".Count", pgErrSummary(err))
			} else if cnt != 5 {
				fail(t, "Protocol."+m.label+".Count", fmt.Sprintf("expected 5, got %d", cnt))
			} else {
				pass(t, "Protocol."+m.label+".Count", fmt.Sprintf("count=%d", cnt))
			}

			// 6. Delete + verify HTTP cross-protocol
			if err := db.Table(m.table).Where("_id = ?", "id-1").Delete(&TypedItem{}).Error; err != nil {
				fail(t, "Protocol."+m.label+".Delete", pgErrSummary(err))
				return
			}
			code, raw := httpExec(t, base, tok, fmt.Sprintf("SELECT _id FROM %s WHERE _id = 'id-1';", m.table))
			if code != http.StatusOK || strings.Contains(string(raw), "id-1") {
				fail(t, "Protocol."+m.label+".CrossVerifyDelete", fmt.Sprintf("status=%d body=%s", code, string(raw)))
				return
			}
			pass(t, "Protocol."+m.label+".Delete", "Delete + HTTP cross-verify passed")
		})
	}
}

// --- Test Group 2: AutoMigrate (1st + 2nd idempotent run), HasTable, Meta & Catalog Queries ---

func TestW60_AutoMigrateAndMeta(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE w60_existing_ref (_id TEXT PRIMARY KEY, label TEXT NOT NULL);")

	t.Run("AutoMigrate_And_HasTable", func(t *testing.T) {
		db, err := openGormMode(t, false, false, "")
		if err != nil {
			fail(t, "AutoMigrate.Open", pgErrSummary(err))
			return
		}
		defer closeGorm(db)

		// First AutoMigrate
		if err := db.AutoMigrate(&AutoMigWidget{}); err != nil {
			fail(t, "AutoMigrate.FirstRun", pgErrSummary(err))
		} else {
			pass(t, "AutoMigrate.FirstRun", "created w60_automig_widgets via default extended mode")
		}

		// Second idempotent AutoMigrate
		if err := db.AutoMigrate(&AutoMigWidget{}); err != nil {
			fail(t, "AutoMigrate.IdempotentSecondRun", pgErrSummary(err))
		} else {
			pass(t, "AutoMigrate.IdempotentSecondRun", "second AutoMigrate call succeeded idempotently")
		}

		// HasTable existing
		sess1 := db.Session(&gorm.Session{})
		hasExisting := sess1.Migrator().HasTable("w60_existing_ref")
		if sess1.Error != nil {
			fail(t, "Migrator.HasTable.Existing", pgErrSummary(sess1.Error))
		} else if !hasExisting {
			fail(t, "Migrator.HasTable.Existing", "returned false for existing table w60_existing_ref")
		} else {
			pass(t, "Migrator.HasTable.Existing", "returned true for w60_existing_ref")
		}

		// HasTable automigrated table
		sessMig := db.Session(&gorm.Session{})
		hasMig := sessMig.Migrator().HasTable(&AutoMigWidget{})
		if sessMig.Error != nil {
			fail(t, "Migrator.HasTable.AutoMigWidget", pgErrSummary(sessMig.Error))
		} else if !hasMig {
			fail(t, "Migrator.HasTable.AutoMigWidget", "returned false for w60_automig_widgets")
		} else {
			pass(t, "Migrator.HasTable.AutoMigWidget", "returned true for w60_automig_widgets")
		}

		// HasTable missing
		sess2 := db.Session(&gorm.Session{})
		hasMissing := sess2.Migrator().HasTable("w60_definitely_missing_999")
		if sess2.Error != nil {
			fail(t, "Migrator.HasTable.Missing", pgErrSummary(sess2.Error))
		} else if hasMissing {
			fail(t, "Migrator.HasTable.Missing", "returned true for missing table")
		} else {
			pass(t, "Migrator.HasTable.Missing", "returned false for missing table")
		}
	})

	t.Run("MetaQueries_SimpleAndExtended", func(t *testing.T) {
		ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
		defer cancel()

		connExt, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), "")) // default CacheStatement (Extended)
		if err != nil {
			fail(t, "Meta.ConnectExtended", pgErrSummary(err))
			return
		}
		defer connExt.Close(ctx)

		connSimple, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), "simple_protocol"))
		if err != nil {
			fail(t, "Meta.ConnectSimple", pgErrSummary(err))
			return
		}
		defer connSimple.Close(ctx)

		probes := []struct {
			name string
			sql  string
		}{
			{"Meta.Select1", "SELECT 1"},
			{"Meta.Version", "SELECT version()"},
			{"Meta.CurrentDatabase", "SELECT current_database()"},
			{"Meta.CurrentSchema", "SELECT current_schema()"},
		}

		for _, p := range probes {
			// Extended
			rows, qerr := connExt.Query(ctx, p.sql)
			if qerr != nil {
				fail(t, p.name+".Extended", pgErrSummary(qerr))
			} else {
				cnt := 0
				var first any
				for rows.Next() {
					vals, verr := rows.Values()
					if verr == nil && len(vals) > 0 && cnt == 0 {
						first = vals[0]
					}
					cnt++
				}
				rerr := rows.Err()
				rows.Close()
				if rerr != nil {
					fail(t, p.name+".Extended", pgErrSummary(rerr))
				} else if cnt != 1 || first == nil || fmt.Sprint(first) == "" {
					fail(t, p.name+".Extended", fmt.Sprintf("rows=%d first=%v", cnt, first))
				} else {
					pass(t, p.name+".Extended", fmt.Sprintf("rows=%d val=%v", cnt, first))
				}
			}
			// Simple
			rowsS, qerrS := connSimple.Query(ctx, p.sql)
			if qerrS != nil {
				fail(t, p.name+".Simple", pgErrSummary(qerrS))
			} else {
				cnt := 0
				var first any
				for rowsS.Next() {
					vals, verr := rowsS.Values()
					if verr == nil && len(vals) > 0 && cnt == 0 {
						first = vals[0]
					}
					cnt++
				}
				rerr := rowsS.Err()
				rowsS.Close()
				if rerr != nil {
					fail(t, p.name+".Simple", pgErrSummary(rerr))
				} else if cnt != 1 || first == nil || fmt.Sprint(first) == "" {
					fail(t, p.name+".Simple", fmt.Sprintf("rows=%d first=%v", cnt, first))
				} else {
					pass(t, p.name+".Simple", fmt.Sprintf("rows=%d val=%v", cnt, first))
				}
			}
		}

		catalogProbes := []struct {
			name string
			sql  string
		}{
			{"Catalog.pg_namespace", "SELECT nspname FROM pg_catalog.pg_namespace"},
			{"Catalog.pg_class", "SELECT relname FROM pg_catalog.pg_class"},
			{"Catalog.pg_type", "SELECT typname FROM pg_catalog.pg_type"},
			{"Catalog.pg_attribute", "SELECT attname FROM pg_catalog.pg_attribute"},
			{"Catalog.information_schema_tables", "SELECT table_name FROM information_schema.tables"},
			{"Catalog.information_schema_tables_current_schema", "SELECT table_name FROM information_schema.tables WHERE table_schema = CURRENT_SCHEMA() AND table_name = 'w60_existing_ref'"},
			{"Catalog.information_schema_columns", "SELECT table_name, column_name FROM information_schema.columns"},
		}
		for _, p := range catalogProbes {
			rows, qerr := connExt.Query(ctx, p.sql)
			if qerr != nil {
				fail(t, p.name, pgErrSummary(qerr))
				continue
			}
			cnt := 0
			for rows.Next() {
				cnt++
			}
			rerr := rows.Err()
			rows.Close()
			if rerr != nil {
				fail(t, p.name, pgErrSummary(rerr))
			} else if cnt == 0 {
				fail(t, p.name, "returned 0 rows")
			} else {
				pass(t, p.name, fmt.Sprintf("rows=%d", cnt))
			}
		}
	})
}

// --- Test Group 3: Identity, INSERT/UPDATE/DELETE ... RETURNING, GORM autoIncrement PK ---

func TestW60_IdentityReturningAndAutoPK(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))

	connExt, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), ""))
	if err != nil {
		fail(t, "Identity.ConnectExt", pgErrSummary(err))
		return
	}
	defer connExt.Close(ctx)

	connSimple, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), "simple_protocol"))
	if err != nil {
		fail(t, "Identity.ConnectSimple", pgErrSummary(err))
		return
	}
	defer connSimple.Close(ctx)

	t.Run("GeneratedByDefault_And_Always", func(t *testing.T) {
		if _, err := connExt.Exec(ctx, "CREATE TABLE w60_id_def (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL, qty BIGINT NOT NULL);"); err != nil {
			fail(t, "Identity.ByDefault.Create", pgErrSummary(err))
			return
		}
		if _, err := connExt.Exec(ctx, "INSERT INTO w60_id_def (name, qty) VALUES ('auto-1', 10);"); err != nil {
			fail(t, "Identity.ByDefault.AutoInsert1", pgErrSummary(err))
			return
		}
		if _, err := connExt.Exec(ctx, "INSERT INTO w60_id_def (name, qty) VALUES ('auto-2', 20);"); err != nil {
			fail(t, "Identity.ByDefault.AutoInsert2", pgErrSummary(err))
			return
		}
		if _, err := connExt.Exec(ctx, "INSERT INTO w60_id_def (id, name, qty) VALUES (100, 'explicit', 30);"); err != nil {
			fail(t, "Identity.ByDefault.ExplicitInsert", pgErrSummary(err))
			return
		}
		var n int
		rows, err := connExt.Query(ctx, "SELECT id, name, qty FROM w60_id_def ORDER BY id ASC;")
		if err != nil {
			fail(t, "Identity.ByDefault.Select", pgErrSummary(err))
			return
		}
		type rrow struct {
			id   int64
			name string
			qty  int64
		}
		var got []rrow
		for rows.Next() {
			var r rrow
			if err := rows.Scan(&r.id, &r.name, &r.qty); err != nil {
				rows.Close()
				fail(t, "Identity.ByDefault.Scan", err.Error())
				return
			}
			got = append(got, r)
			n++
		}
		rerr := rows.Err()
		rows.Close()
		if rerr != nil || n != 3 || got[0].id != 1 || got[1].id != 2 || got[2].id != 100 {
			fail(t, "Identity.ByDefault", fmt.Sprintf("err=%v rows=%+v", rerr, got))
		} else {
			pass(t, "Identity.ByDefault", fmt.Sprintf("rows=%+v", got))
		}

		// GENERATED ALWAYS AS IDENTITY
		if _, err := connExt.Exec(ctx, "CREATE TABLE w60_id_always (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label TEXT NOT NULL);"); err != nil {
			fail(t, "Identity.Always.Create", pgErrSummary(err))
			return
		}
		if _, err := connExt.Exec(ctx, "INSERT INTO w60_id_always (label) VALUES ('auto-ok');"); err != nil {
			fail(t, "Identity.Always.AutoInsert", pgErrSummary(err))
			return
		}
		_, ovErr := connExt.Exec(ctx, "INSERT INTO w60_id_always (id, label) VALUES (42, 'forbidden');")
		if ovErr == nil {
			fail(t, "Identity.Always.RejectExplicit", "explicit id=42 unexpectedly succeeded")
		} else {
			pass(t, "Identity.Always.RejectExplicit", pgErrSummary(ovErr))
		}
	})

	t.Run("Returning_InsertUpdateDelete", func(t *testing.T) {
		// INSERT ... RETURNING id (Extended)
		var retID int64
		var retName string
		if err := connExt.QueryRow(ctx, "INSERT INTO w60_id_def (name, qty) VALUES ('ret-ext', 50) RETURNING id, name;").Scan(&retID, &retName); err != nil {
			fail(t, "Returning.Insert.Extended", pgErrSummary(err))
		} else if retID <= 0 || retName != "ret-ext" {
			fail(t, "Returning.Insert.Extended", fmt.Sprintf("unexpected id=%d name=%q", retID, retName))
		} else {
			pass(t, "Returning.Insert.Extended", fmt.Sprintf("id=%d name=%q", retID, retName))
		}

		// INSERT ... RETURNING id (Simple)
		var retIDSimple int64
		if err := connSimple.QueryRow(ctx, "INSERT INTO w60_id_def (name, qty) VALUES ('ret-simple', 60) RETURNING id;").Scan(&retIDSimple); err != nil {
			fail(t, "Returning.Insert.Simple", pgErrSummary(err))
		} else if retIDSimple <= 0 || retIDSimple == retID {
			fail(t, "Returning.Insert.Simple", fmt.Sprintf("unexpected id=%d (prev=%d)", retIDSimple, retID))
		} else {
			pass(t, "Returning.Insert.Simple", fmt.Sprintf("id=%d", retIDSimple))
		}

		// UPDATE ... RETURNING
		if retID > 0 {
			var updID, updQty int64
			if err := connExt.QueryRow(ctx, "UPDATE w60_id_def SET qty = qty + 5 WHERE id = $1 RETURNING id, qty;", retID).Scan(&updID, &updQty); err != nil {
				fail(t, "Returning.Update.Extended", pgErrSummary(err))
			} else if updID != retID || updQty != 55 {
				fail(t, "Returning.Update.Extended", fmt.Sprintf("expected (%d,55) got (%d,%d)", retID, updID, updQty))
			} else {
				pass(t, "Returning.Update.Extended", fmt.Sprintf("id=%d qty=%d", updID, updQty))
			}
		}

		// UPDATE ... RETURNING (Simple)
		if retIDSimple > 0 {
			var updQty int64
			if err := connSimple.QueryRow(ctx, fmt.Sprintf("UPDATE w60_id_def SET qty = 66 WHERE id = %d RETURNING qty;", retIDSimple)).Scan(&updQty); err != nil {
				fail(t, "Returning.Update.Simple", pgErrSummary(err))
			} else if updQty != 66 {
				fail(t, "Returning.Update.Simple", fmt.Sprintf("expected 66 got %d", updQty))
			} else {
				pass(t, "Returning.Update.Simple", fmt.Sprintf("id=%d qty=%d", retIDSimple, updQty))
			}
		}

		// DELETE ... RETURNING (Extended)
		if retID > 0 {
			var delID int64
			var delName string
			if err := connExt.QueryRow(ctx, "DELETE FROM w60_id_def WHERE id = $1 RETURNING id, name;", retID).Scan(&delID, &delName); err != nil {
				fail(t, "Returning.Delete.Extended", pgErrSummary(err))
			} else if delID != retID || delName != "ret-ext" {
				fail(t, "Returning.Delete.Extended", fmt.Sprintf("expected (%d,ret-ext) got (%d,%q)", retID, delID, delName))
			} else {
				var checkCnt int64
				_ = connExt.QueryRow(ctx, "SELECT COUNT(*) FROM w60_id_def WHERE id = $1;", retID).Scan(&checkCnt)
				if checkCnt != 0 {
					fail(t, "Returning.Delete.Extended", fmt.Sprintf("deleted row still present count=%d", checkCnt))
				} else {
					pass(t, "Returning.Delete.Extended", fmt.Sprintf("deleted id=%d name=%q and verified absent", delID, delName))
				}
			}
		}

		// DELETE ... RETURNING (Simple)
		if retIDSimple > 0 {
			var delID int64
			if err := connSimple.QueryRow(ctx, fmt.Sprintf("DELETE FROM w60_id_def WHERE id = %d RETURNING id;", retIDSimple)).Scan(&delID); err != nil {
				fail(t, "Returning.Delete.Simple", pgErrSummary(err))
			} else if delID != retIDSimple {
				fail(t, "Returning.Delete.Simple", fmt.Sprintf("expected %d got %d", retIDSimple, delID))
			} else {
				pass(t, "Returning.Delete.Simple", fmt.Sprintf("deleted id=%d", delID))
			}
		}

		// Rollback INSERT ... RETURNING does not persist
		tx, err := connExt.Begin(ctx)
		if err != nil {
			fail(t, "Returning.InsertRollback.Begin", pgErrSummary(err))
			return
		}
		var rbID int64
		if err := tx.QueryRow(ctx, "INSERT INTO w60_id_def (name, qty) VALUES ('rb-ret', 99) RETURNING id;").Scan(&rbID); err != nil {
			_ = tx.Rollback(ctx)
			fail(t, "Returning.InsertRollback", pgErrSummary(err))
		} else {
			if rerr := tx.Rollback(ctx); rerr != nil {
				fail(t, "Returning.InsertRollback.Rollback", pgErrSummary(rerr))
				return
			}
			var checkName string
			err := connExt.QueryRow(ctx, "SELECT name FROM w60_id_def WHERE id = $1;", rbID).Scan(&checkName)
			if !errors.Is(err, pgx.ErrNoRows) {
				fail(t, "Returning.InsertRollback", fmt.Sprintf("row leaked after rollback: id=%d name=%q err=%v", rbID, checkName, err))
			} else {
				pass(t, "Returning.InsertRollback", fmt.Sprintf("rolled back id=%d not persisted", rbID))
			}
		}
	})

	t.Run("Gorm_AutoIncrementPK", func(t *testing.T) {
		httpMustExec(t, base, tok, "CREATE TABLE w60_autopk_ext (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);")
		httpMustExec(t, base, tok, "CREATE TABLE w60_autopk_prep (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);")
		httpMustExec(t, base, tok, "CREATE TABLE w60_autopk_simple (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);")
		httpMustExec(t, base, tok, "CREATE TABLE w60_autopk_exec (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);")

		check := func(label string, simple, prepare bool, extra string, run func(*gorm.DB) (int64, error)) {
			db, err := openGormMode(t, simple, prepare, extra)
			if err != nil {
				fail(t, label, pgErrSummary(err))
				return
			}
			defer closeGorm(db)
			id, err := run(db)
			if err != nil {
				fail(t, label, pgErrSummary(err))
			} else if id <= 0 {
				fail(t, label, fmt.Sprintf("returned ID=%d (expected >0)", id))
			} else {
				pass(t, label, fmt.Sprintf("assigned ID=%d via GORM Create RETURNING", id))
			}
		}

		check("Gorm.AutoIncrementPK.Extended", false, false, "", func(db *gorm.DB) (int64, error) {
			r := AutoPKExt{Name: "ext"}
			return r.ID, db.Create(&r).Error
		})
		check("Gorm.AutoIncrementPK.PrepareStmt", false, true, "", func(db *gorm.DB) (int64, error) {
			r := AutoPKPrep{Name: "prep"}
			return r.ID, db.Create(&r).Error
		})
		check("Gorm.AutoIncrementPK.Simple", true, false, "", func(db *gorm.DB) (int64, error) {
			r := AutoPKSimple{Name: "simple"}
			return r.ID, db.Create(&r).Error
		})
		check("Gorm.AutoIncrementPK.ExecMode", false, false, "default_query_exec_mode=exec", func(db *gorm.DB) (int64, error) {
			r := AutoPKExec{Name: "exec"}
			return r.ID, db.Create(&r).Error
		})
	})
}

// --- Test Group 4: Reversed JOIN, Atomic Arithmetic UPDATE (gorm.Expr), Tx/Savepoints/Preload/Pool ---

func TestW60_JoinsArithmeticUpdateAndTx(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))

	httpMustExec(t, base, tok, "CREATE TABLE w60_orgs (_id TEXT PRIMARY KEY, org_name TEXT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE w60_members (_id TEXT PRIMARY KEY, org_id TEXT NOT NULL, member_name TEXT NOT NULL, role TEXT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE w60_counters (_id TEXT PRIMARY KEY, val BIGINT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE w60_pool_items (_id TEXT PRIMARY KEY, worker BIGINT NOT NULL, val BIGINT NOT NULL);")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		fail(t, "JoinsTx.Open", pgErrSummary(err))
		return
	}
	defer closeGorm(db)

	orgs := []AssocOrg{
		{ID: "org-1", OrgName: "Acme Media"},
		{ID: "org-2", OrgName: "Empty Org"},
	}
	for i := range orgs {
		if err := db.Create(&orgs[i]).Error; err != nil {
			fail(t, "JoinsTx.SeedOrgs", pgErrSummary(err))
			return
		}
	}
	members := []AssocMember{
		{ID: "mem-1", OrgID: "org-1", MemberName: "Ayu", Role: "admin"},
		{ID: "mem-2", OrgID: "org-1", MemberName: "Budi", Role: "editor"},
	}
	for i := range members {
		if err := db.Create(&members[i]).Error; err != nil {
			fail(t, "JoinsTx.SeedMembers", pgErrSummary(err))
			return
		}
	}

	t.Run("InnerAndLeftJoins_CanonicalAndReversed", func(t *testing.T) {
		type JoinRow struct {
			MemberID   string `gorm:"column:member_id"`
			MemberName string `gorm:"column:member_name"`
			OrgName    string `gorm:"column:org_name"`
		}
		var fwd []JoinRow
		if err := db.Table("w60_members").
			Select("w60_members._id AS member_id, w60_members.member_name AS member_name, w60_orgs.org_name AS org_name").
			Joins("INNER JOIN w60_orgs ON w60_members.org_id = w60_orgs._id").
			Order("w60_members._id ASC").
			Scan(&fwd).Error; err != nil {
			fail(t, "Join.Inner.Canonical", pgErrSummary(err))
		} else if len(fwd) != 2 || fwd[0].OrgName != "Acme Media" || fwd[1].MemberName != "Budi" {
			fail(t, "Join.Inner.Canonical", fmt.Sprintf("rows=%+v", fwd))
		} else {
			pass(t, "Join.Inner.Canonical", fmt.Sprintf("rows=%d first=%+v", len(fwd), fwd[0]))
		}

		var rev []JoinRow
		if err := db.Table("w60_members").
			Select("w60_members._id AS member_id, w60_members.member_name AS member_name, w60_orgs.org_name AS org_name").
			Joins("INNER JOIN w60_orgs ON w60_orgs._id = w60_members.org_id").
			Order("w60_members._id ASC").
			Scan(&rev).Error; err != nil {
			fail(t, "Join.Inner.ReversedOnOrder", pgErrSummary(err))
		} else if len(rev) != len(fwd) || len(rev) != 2 || rev[0].OrgName != "Acme Media" || rev[1].MemberName != "Budi" {
			fail(t, "Join.Inner.ReversedOnOrder", fmt.Sprintf("canonical=%d reversed=%d rows=%+v", len(fwd), len(rev), rev))
		} else {
			pass(t, "Join.Inner.ReversedOnOrder", fmt.Sprintf("rows=%d matches canonical", len(rev)))
		}

		type LeftJoinRow struct {
			OrgID      string  `gorm:"column:org_id"`
			OrgName    string  `gorm:"column:org_name"`
			MemberName *string `gorm:"column:member_name"`
		}
		var leftFwd, leftRev []LeftJoinRow
		if err := db.Table("w60_orgs").
			Select("w60_orgs._id AS org_id, w60_orgs.org_name AS org_name, w60_members.member_name AS member_name").
			Joins("LEFT JOIN w60_members ON w60_orgs._id = w60_members.org_id").
			Order("w60_orgs._id ASC").
			Scan(&leftFwd).Error; err != nil {
			fail(t, "Join.Left.Canonical", pgErrSummary(err))
		} else if len(leftFwd) != 3 {
			fail(t, "Join.Left.Canonical", fmt.Sprintf("expected 3 rows (2 members + 1 empty org), got %+v", leftFwd))
		} else {
			pass(t, "Join.Left.Canonical", fmt.Sprintf("rows=%d", len(leftFwd)))
		}

		if err := db.Table("w60_orgs").
			Select("w60_orgs._id AS org_id, w60_orgs.org_name AS org_name, w60_members.member_name AS member_name").
			Joins("LEFT JOIN w60_members ON w60_members.org_id = w60_orgs._id").
			Order("w60_orgs._id ASC").
			Scan(&leftRev).Error; err != nil {
			fail(t, "Join.Left.ReversedOnOrder", pgErrSummary(err))
		} else if len(leftRev) != 3 {
			fail(t, "Join.Left.ReversedOnOrder", fmt.Sprintf("expected 3 rows, got %+v", leftRev))
		} else {
			pass(t, "Join.Left.ReversedOnOrder", fmt.Sprintf("rows=%d matches canonical", len(leftRev)))
		}
	})

	t.Run("AtomicArithmeticUpdate", func(t *testing.T) {
		seeds := []CounterRow{
			{ID: "c_ext", Val: 10},
			{ID: "c_simp", Val: 11},
			{ID: "c_prep", Val: 15},
		}
		for i := range seeds {
			if err := db.Create(&seeds[i]).Error; err != nil {
				fail(t, "ArithmeticUpdate.Seed", pgErrSummary(err))
				return
			}
		}
		// Extended gorm.Expr + 1 (independent row c_ext)
		if err := db.Model(&CounterRow{}).Where("_id = ?", "c_ext").Update("val", gorm.Expr("val + ?", 1)).Error; err != nil {
			fail(t, "ArithmeticUpdate.Extended.Plus1", pgErrSummary(err))
		} else {
			var c CounterRow
			_ = db.Where("_id = ?", "c_ext").First(&c).Error
			if c.Val != 11 {
				fail(t, "ArithmeticUpdate.Extended.Plus1", fmt.Sprintf("expected 11, got %d", c.Val))
			} else {
				pass(t, "ArithmeticUpdate.Extended.Plus1", "10 -> 11 via gorm.Expr(val + 1)")
			}
		}

		// Simple protocol gorm.Expr + 4 (independent row c_simp)
		dbSimple, err := openGormMode(t, true, false, "")
		if err != nil {
			fail(t, "ArithmeticUpdate.Simple.Open", pgErrSummary(err))
		} else {
			defer closeGorm(dbSimple)
			if err := dbSimple.Model(&CounterRow{}).Where("_id = ?", "c_simp").Update("val", gorm.Expr("val + ?", 4)).Error; err != nil {
				fail(t, "ArithmeticUpdate.Simple.Plus4", pgErrSummary(err))
			} else {
				var c CounterRow
				_ = dbSimple.Where("_id = ?", "c_simp").First(&c).Error
				if c.Val != 15 {
					fail(t, "ArithmeticUpdate.Simple.Plus4", fmt.Sprintf("expected 15, got %d", c.Val))
				} else {
					pass(t, "ArithmeticUpdate.Simple.Plus4", "11 -> 15 via Simple gorm.Expr(val + 4)")
				}
			}
		}

		// PrepareStmt gorm.Expr - 5 (independent row c_prep)
		dbPrep, err := openGormMode(t, false, true, "")
		if err != nil {
			fail(t, "ArithmeticUpdate.PrepareStmt.Open", pgErrSummary(err))
		} else {
			defer closeGorm(dbPrep)
			if err := dbPrep.Model(&CounterRow{}).Where("_id = ?", "c_prep").Update("val", gorm.Expr("val - ?", 5)).Error; err != nil {
				fail(t, "ArithmeticUpdate.PrepareStmt.Minus5", pgErrSummary(err))
			} else {
				var c CounterRow
				_ = dbPrep.Where("_id = ?", "c_prep").First(&c).Error
				if c.Val != 10 {
					fail(t, "ArithmeticUpdate.PrepareStmt.Minus5", fmt.Sprintf("expected 10, got %d", c.Val))
				} else {
					pass(t, "ArithmeticUpdate.PrepareStmt.Minus5", "15 -> 10 via PrepareStmt gorm.Expr(val - 5)")
				}
			}
		}
	})

	t.Run("Tx_Savepoints_Nested_Preload_Pool", func(t *testing.T) {
		sentinel := errors.New("force rollback")
		err := db.Transaction(func(tx *gorm.DB) error {
			if err := tx.Create(&AssocMember{ID: "mem-rb", OrgID: "org-1", MemberName: "Rolled", Role: "viewer"}).Error; err != nil {
				return err
			}
			return sentinel
		})
		if !errors.Is(err, sentinel) {
			fail(t, "Tx.CommitRollback", fmt.Sprintf("expected sentinel, got %v", err))
		} else {
			var chk []AssocMember
			if err := db.Where("_id = ?", "mem-rb").Find(&chk).Error; err != nil || len(chk) != 0 {
				fail(t, "Tx.CommitRollback", fmt.Sprintf("rollback leaked: err=%v rows=%+v", err, chk))
			} else if err := db.Transaction(func(tx *gorm.DB) error {
				return tx.Create(&AssocMember{ID: "mem-ok", OrgID: "org-1", MemberName: "Committed", Role: "viewer"}).Error
			}); err != nil {
				fail(t, "Tx.CommitRollback", pgErrSummary(err))
			} else {
				pass(t, "Tx.CommitRollback", "rollback hid mem-rb, commit persisted mem-ok")
			}
		}

		// Savepoint + nested tx
		nestedSentinel := errors.New("nested abort")
		err = db.Transaction(func(tx *gorm.DB) error {
			if err := tx.Create(&AssocMember{ID: "mem-nt-outer", OrgID: "org-1", MemberName: "NOuter", Role: "dev"}).Error; err != nil {
				return err
			}
			nerr := tx.Transaction(func(tx2 *gorm.DB) error {
				if err := tx2.Create(&AssocMember{ID: "mem-nt-inner", OrgID: "org-1", MemberName: "NInner", Role: "dev"}).Error; err != nil {
					return err
				}
				return nestedSentinel
			})
			if !errors.Is(nerr, nestedSentinel) {
				return fmt.Errorf("unexpected nested err: %w", nerr)
			}
			return nil
		})
		if err != nil {
			fail(t, "Tx.NestedSavepoint", pgErrSummary(err))
		} else {
			var outer, inner []AssocMember
			e1 := db.Where("_id = ?", "mem-nt-outer").Find(&outer).Error
			e2 := db.Where("_id = ?", "mem-nt-inner").Find(&inner).Error
			if e1 != nil || len(outer) != 1 || e2 != nil || len(inner) != 0 {
				fail(t, "Tx.NestedSavepoint", fmt.Sprintf("outer=%+v(err=%v) inner=%+v(err=%v)", outer, e1, inner, e2))
			} else {
				pass(t, "Tx.NestedSavepoint", "outer committed, inner rolled back via savepoint")
			}
		}

		// Preload has-many
		var loaded []AssocOrg
		if err := db.Preload("Members").Order("_id ASC").Find(&loaded).Error; err != nil {
			fail(t, "Associations.PreloadHasMany", pgErrSummary(err))
		} else if len(loaded) != 2 || len(loaded[0].Members) < 2 {
			fail(t, "Associations.PreloadHasMany", fmt.Sprintf("unexpected preload: %+v", loaded))
		} else {
			pass(t, "Associations.PreloadHasMany", fmt.Sprintf("orgs=%d org1_members=%d", len(loaded), len(loaded[0].Members)))
		}

		// Connection pool concurrency with typed GORM Create
		sqlDB, err := db.DB()
		if err != nil {
			fail(t, "Pool.Concurrency10", err.Error())
			return
		}
		sqlDB.SetMaxOpenConns(8)
		sqlDB.SetMaxIdleConns(4)
		var wg sync.WaitGroup
		errCh := make(chan error, 10)
		for i := 0; i < 10; i++ {
			wg.Add(1)
			go func(id int) {
				defer wg.Done()
				row := PoolItem{ID: fmt.Sprintf("pool-%d", id), Worker: int64(id), Val: int64(id * 100)}
				if err := db.Create(&row).Error; err != nil {
					errCh <- fmt.Errorf("worker %d create: %w", id, err)
					return
				}
				var got PoolItem
				if err := db.Where("_id = ?", row.ID).First(&got).Error; err != nil {
					errCh <- fmt.Errorf("worker %d read: %w", id, err)
					return
				}
				if got.Val != row.Val {
					errCh <- fmt.Errorf("worker %d mismatch: got %d want %d", id, got.Val, row.Val)
				}
			}(i)
		}
		wg.Wait()
		close(errCh)
		var poolErrs []string
		for e := range errCh {
			poolErrs = append(poolErrs, e.Error())
		}
		if len(poolErrs) > 0 {
			fail(t, "Pool.Concurrency10", strings.Join(poolErrs, "; "))
		} else {
			pass(t, "Pool.Concurrency10", "10 concurrent workers typed GORM Create + First passed")
		}
	})
}

// --- Test Group 5: Negative Controls (22P02 invalid bindings, RETURNING qty+1, SQLSTATEs) ---

func TestW60_NegativeControls(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE w60_neg (_id TEXT PRIMARY KEY, qty BIGINT NOT NULL, active BOOLEAN NOT NULL, created_at TIMESTAMP NOT NULL);")
	pgSeedSimple(t, ctx, "INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('n1', 5, true, '2026-12-21T12:00:00Z');")

	checkInvalidParam := func(name, sql string, oid uint32, val string) {
		conn, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), ""))
		if err != nil {
			fail(t, name+".Connect", pgErrSummary(err))
			return
		}
		defer conn.Close(ctx)
		rr := conn.PgConn().ExecParams(ctx, sql, [][]byte{[]byte(val)}, []uint32{oid}, []int16{0}, nil)
		for rr.NextRow() {
		}
		_, err = rr.Close()
		if err == nil {
			fail(t, name, fmt.Sprintf("expected SQLSTATE 22P02 for oid=%d val=%q, got nil error", oid, val))
			return
		}
		code := pgErrCode(err)
		if code != "22P02" {
			fail(t, name, fmt.Sprintf("expected SQLSTATE 22P02, got %s", pgErrSummary(err)))
			return
		}
		pass(t, name, pgErrSummary(err))
	}

	checkInvalidParam("Neg.InvalidIntBinding_22P02",
		"INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('bad-int', $1, true, '2026-12-21T12:00:00Z');",
		20, "not-an-int")
	checkInvalidParam("Neg.InvalidBoolBinding_22P02",
		"INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('bad-bool', 1, $1, '2026-12-21T12:00:00Z');",
		16, "not-a-bool")
	checkInvalidParam("Neg.InvalidTimestampBinding_22P02",
		"INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('bad-ts', 1, true, $1);",
		1114, "not-a-timestamp")

	conn, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), ""))
	if err != nil {
		fail(t, "Neg.Connect", pgErrSummary(err))
		return
	}
	defer conn.Close(ctx)

	// INSERT ... RETURNING qty + 1 MUST fail explicitly
	var dummy int64
	retExprErr := conn.QueryRow(ctx, "INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('bad-ret-expr', 7, true, '2026-12-21T12:00:00Z') RETURNING qty + 1;").Scan(&dummy)
	if retExprErr == nil {
		fail(t, "Neg.InsertReturningExpr", fmt.Sprintf("expected error for RETURNING qty + 1, got value=%d", dummy))
	} else {
		pass(t, "Neg.InsertReturningExpr", pgErrSummary(retExprErr))
	}

	// Same check in Simple protocol
	connS, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), "simple_protocol"))
	if err != nil {
		fail(t, "Neg.ConnectSimple", pgErrSummary(err))
		return
	}
	defer connS.Close(ctx)
	retExprErrS := connS.QueryRow(ctx, "INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('bad-ret-expr-s', 7, true, '2026-12-21T12:00:00Z') RETURNING qty + 1;").Scan(&dummy)
	if retExprErrS == nil {
		fail(t, "Neg.InsertReturningExpr.Simple", fmt.Sprintf("expected error for RETURNING qty + 1, got value=%d", dummy))
	} else {
		pass(t, "Neg.InsertReturningExpr.Simple", pgErrSummary(retExprErrS))
	}

	// Duplicate PK, missing table, syntax error, aborted tx 25P02
	_, dupErr := conn.Exec(ctx, "INSERT INTO w60_neg (_id, qty, active, created_at) VALUES ('n1', 9, false, '2026-12-21T12:00:00Z');")
	if dupErr == nil {
		fail(t, "Neg.DuplicatePK", "expected duplicate PK error")
	} else {
		pass(t, "Neg.DuplicatePK", pgErrSummary(dupErr))
	}

	_, missErr := conn.Exec(ctx, "SELECT _id FROM w60_missing_table_xyz;")
	if missErr == nil {
		fail(t, "Neg.MissingTable", "expected missing table error")
	} else {
		pass(t, "Neg.MissingTable", pgErrSummary(missErr))
	}

	_, synErr := conn.Exec(ctx, "SELEC BROKEN SYNTAX;")
	if synErr == nil {
		fail(t, "Neg.SyntaxError", "expected syntax error")
	} else {
		pass(t, "Neg.SyntaxError", pgErrSummary(synErr))
	}

	if _, err := conn.Exec(ctx, "BEGIN"); err != nil {
		fail(t, "Neg.TxAbort25P02", "BEGIN: "+pgErrSummary(err))
	} else {
		_, _ = conn.Exec(ctx, "SELECT _id FROM w60_missing_table_xyz;")
		_, afterAbortErr := conn.Exec(ctx, "SELECT _id FROM w60_neg;")
		_, rbErr := conn.Exec(ctx, "ROLLBACK")
		if afterAbortErr == nil || pgErrCode(afterAbortErr) != "25P02" || rbErr != nil {
			fail(t, "Neg.TxAbort25P02", fmt.Sprintf("afterAbort=%s rb=%s", pgErrSummary(afterAbortErr), pgErrSummary(rbErr)))
		} else {
			pass(t, "Neg.TxAbort25P02", pgErrSummary(afterAbortErr))
		}
	}
}

// --- Test Group 6: Four Synthetic Business Workloads ---

func TestW60_Workload_DigitalSignage(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE ds_playlists (_id TEXT PRIMARY KEY, title TEXT NOT NULL, duration_sec BIGINT NOT NULL, item_count BIGINT NOT NULL, active BOOLEAN NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE ds_devices (_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, location TEXT NOT NULL, status TEXT NOT NULL, current_playlist_id TEXT NOT NULL, last_heartbeat BIGINT NOT NULL, app_version TEXT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE ds_schedules (_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, playlist_id TEXT NOT NULL, start_hour BIGINT NOT NULL, end_hour BIGINT NOT NULL, priority BIGINT NOT NULL, enabled BOOLEAN NOT NULL);")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		fail(t, "Workload.DigitalSignage.Open", pgErrSummary(err))
		return
	}
	defer closeGorm(db)

	playlists := []DSPlaylist{
		{ID: "pl-morning", Title: "Morning Welcome Loop", DurationSec: 180, ItemCount: 6, Active: true},
		{ID: "pl-promo", Title: "Afternoon Promo Reel", DurationSec: 240, ItemCount: 8, Active: true},
		{ID: "pl-night", Title: "After Hours Ambient", DurationSec: 300, ItemCount: 4, Active: false},
	}
	for i := range playlists {
		if err := db.Create(&playlists[i]).Error; err != nil {
			fail(t, "Workload.DigitalSignage.TypedCreatePlaylists", pgErrSummary(err))
			return
		}
	}

	baseTS := int64(1766336000)
	devices := []DSDevice{
		{ID: "dev-1", DeviceName: "Lobby-East-4K", Location: "Tower A Lobby", Status: "online", CurrentPlaylistID: "pl-morning", LastHeartbeat: baseTS, AppVersion: "2.4.0"},
		{ID: "dev-2", DeviceName: "Lobby-West-4K", Location: "Tower A Lobby", Status: "online", CurrentPlaylistID: "pl-morning", LastHeartbeat: baseTS, AppVersion: "2.4.0"},
		{ID: "dev-3", DeviceName: "Cafe-Menu-1", Location: "Floor 2 Cafe", Status: "online", CurrentPlaylistID: "pl-promo", LastHeartbeat: baseTS, AppVersion: "2.4.1"},
		{ID: "dev-4", DeviceName: "Elevator-Bank-B", Location: "Floor 5", Status: "online", CurrentPlaylistID: "pl-morning", LastHeartbeat: baseTS, AppVersion: "2.4.0"},
		{ID: "dev-5", DeviceName: "Kiosk-Entry-1", Location: "Main Gate", Status: "degraded", CurrentPlaylistID: "pl-promo", LastHeartbeat: baseTS, AppVersion: "2.3.9"},
	}
	for i := range devices {
		if err := db.Create(&devices[i]).Error; err != nil {
			fail(t, "Workload.DigitalSignage.TypedCreateDevices", pgErrSummary(err))
			return
		}
	}

	schedules := []DSSchedule{
		{ID: "sch-1", DeviceID: "dev-1", PlaylistID: "pl-morning", StartHour: 6, EndHour: 12, Priority: 10, Enabled: true},
		{ID: "sch-2", DeviceID: "dev-2", PlaylistID: "pl-morning", StartHour: 6, EndHour: 12, Priority: 10, Enabled: true},
		{ID: "sch-3", DeviceID: "dev-3", PlaylistID: "pl-promo", StartHour: 12, EndHour: 18, Priority: 20, Enabled: true},
		{ID: "sch-4", DeviceID: "dev-4", PlaylistID: "pl-morning", StartHour: 7, EndHour: 19, Priority: 5, Enabled: true},
		{ID: "sch-5", DeviceID: "dev-5", PlaylistID: "pl-promo", StartHour: 8, EndHour: 20, Priority: 15, Enabled: true},
		{ID: "sch-6", DeviceID: "dev-1", PlaylistID: "pl-night", StartHour: 20, EndHour: 6, Priority: 1, Enabled: false},
	}
	for i := range schedules {
		if err := db.Create(&schedules[i]).Error; err != nil {
			fail(t, "Workload.DigitalSignage.TypedCreateSchedules", pgErrSummary(err))
			return
		}
	}

	type ActiveScheduleView struct {
		ScheduleID  string `gorm:"column:schedule_id"`
		Title       string `gorm:"column:title"`
		DurationSec int64  `gorm:"column:duration_sec"`
		Priority    int64  `gorm:"column:priority"`
	}
	var views []ActiveScheduleView
	if err := db.Table("ds_schedules").
		Select("ds_schedules._id AS schedule_id, ds_playlists.title AS title, ds_playlists.duration_sec AS duration_sec, ds_schedules.priority AS priority").
		Joins("INNER JOIN ds_playlists ON ds_playlists._id = ds_schedules.playlist_id").
		Where("ds_schedules.enabled = ?", true).
		Order("ds_schedules.priority DESC").
		Limit(10).
		Scan(&views).Error; err != nil {
		fail(t, "Workload.DigitalSignage.ReversedJoinLimit", pgErrSummary(err))
		return
	}
	if len(views) != 5 || views[0].ScheduleID != "sch-3" {
		fail(t, "Workload.DigitalSignage.ReversedJoinLimit", fmt.Sprintf("rows=%+v", views))
		return
	}

	// Transactional playlist reassignment rollback then commit
	abortErr := errors.New("abort reassignment")
	_ = db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&DSDevice{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		if err := tx.Model(&DSSchedule{}).Where("_id = ?", "sch-1").Update("playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		return abortErr
	})
	var chk DSDevice
	if err := db.Where("_id = ?", "dev-1").First(&chk).Error; err != nil || chk.CurrentPlaylistID != "pl-morning" {
		fail(t, "Workload.DigitalSignage.TxRollback", fmt.Sprintf("err=%v dev=%+v", err, chk))
		return
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&DSDevice{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		return tx.Model(&DSSchedule{}).Where("_id = ?", "sch-1").Update("playlist_id", "pl-promo").Error
	}); err != nil {
		fail(t, "Workload.DigitalSignage.TxCommit", pgErrSummary(err))
		return
	}

	// Concurrent heartbeats via typed GORM Updates
	sqlDB, _ := db.DB()
	sqlDB.SetMaxOpenConns(8)
	sqlDB.SetMaxIdleConns(4)
	var wg sync.WaitGroup
	errCh := make(chan error, 16)
	for i := 0; i < 5; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			devID := fmt.Sprintf("dev-%d", idx+1)
			for beat := int64(1); beat <= 4; beat++ {
				ts := baseTS + beat*30 + int64(idx)
				if err := db.Model(&DSDevice{}).Where("_id = ?", devID).Updates(map[string]any{
					"status":         "online",
					"last_heartbeat": ts,
				}).Error; err != nil {
					errCh <- fmt.Errorf("%s beat %d: %w", devID, beat, err)
					return
				}
			}
		}(i)
	}
	wg.Wait()
	close(errCh)
	for e := range errCh {
		fail(t, "Workload.DigitalSignage.Heartbeats", e.Error())
		return
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, status, current_playlist_id, last_heartbeat FROM ds_devices WHERE _id = 'dev-1';")
	if code != http.StatusOK || !strings.Contains(string(raw), "pl-promo") || !strings.Contains(string(raw), fmt.Sprintf("%d", baseTS+120)) {
		fail(t, "Workload.DigitalSignage.HTTPCrossVerify", fmt.Sprintf("status=%d body=%s", code, string(raw)))
		return
	}
	pass(t, "Workload.DigitalSignage", "typed GORM structs, reversed JOIN+Limit(10), tx rollback/commit, 20 concurrent heartbeats, HTTP cross-verify passed")
}

func TestW60_Workload_SocialPlatform(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE sp_users (_id TEXT PRIMARY KEY, handle TEXT NOT NULL, display_name TEXT NOT NULL, bio TEXT NOT NULL, verified BOOLEAN NOT NULL, created_at BIGINT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE sp_posts (_id TEXT PRIMARY KEY, author_id TEXT NOT NULL, body TEXT NOT NULL, like_count BIGINT NOT NULL, comment_count BIGINT NOT NULL, published BOOLEAN NOT NULL, created_at BIGINT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE sp_comments (_id TEXT PRIMARY KEY, post_id TEXT NOT NULL, author_id TEXT NOT NULL, body TEXT NOT NULL, created_at BIGINT NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE sp_likes (_id TEXT PRIMARY KEY, post_id TEXT NOT NULL, user_id TEXT NOT NULL, created_at BIGINT NOT NULL);")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		fail(t, "Workload.SocialPlatform.Open", pgErrSummary(err))
		return
	}
	defer closeGorm(db)

	baseTS := int64(1766337000)
	users := []SPUser{
		{ID: "u-1", Handle: "nina_dev", DisplayName: "Nina", Bio: "Systems engineer", Verified: true, CreatedAt: baseTS},
		{ID: "u-2", Handle: "raka_io", DisplayName: "Raka", Bio: "DB enthusiast", Verified: false, CreatedAt: baseTS + 10},
		{ID: "u-3", Handle: "sari_ux", DisplayName: "Sari", Bio: "Designer", Verified: true, CreatedAt: baseTS + 20},
	}
	for i := range users {
		if err := db.Create(&users[i]).Error; err != nil {
			fail(t, "Workload.SocialPlatform.TypedCreateUsers", pgErrSummary(err))
			return
		}
	}

	posts := []SPPost{
		{ID: "post-1", AuthorID: "u-1", Body: "Extended protocol works", LikeCount: 2, CommentCount: 1, Published: true, CreatedAt: baseTS + 100},
		{ID: "post-2", AuthorID: "u-2", Body: "Draft entry", LikeCount: 0, CommentCount: 0, Published: false, CreatedAt: baseTS + 200},
		{ID: "post-3", AuthorID: "u-3", Body: "Atomic counters", LikeCount: 0, CommentCount: 0, Published: true, CreatedAt: baseTS + 300},
	}
	for i := range posts {
		if err := db.Create(&posts[i]).Error; err != nil {
			fail(t, "Workload.SocialPlatform.TypedCreatePosts", pgErrSummary(err))
			return
		}
	}
	if err := db.Create(&SPComment{ID: "cm-1", PostID: "post-1", AuthorID: "u-2", Body: "Nice!", CreatedAt: baseTS + 110}).Error; err != nil {
		fail(t, "Workload.SocialPlatform.TypedCreateComment", pgErrSummary(err))
		return
	}

	// Feed JOIN with .Limit(10)
	type FeedItem struct {
		PostID    string `gorm:"column:post_id"`
		Handle    string `gorm:"column:handle"`
		LikeCount int64  `gorm:"column:like_count"`
	}
	var feed []FeedItem
	if err := db.Table("sp_posts").
		Select("sp_posts._id AS post_id, sp_users.handle AS handle, sp_posts.like_count AS like_count").
		Joins("INNER JOIN sp_users ON sp_posts.author_id = sp_users._id").
		Where("sp_posts.published = ?", true).
		Order("sp_posts.created_at DESC").
		Limit(10).
		Scan(&feed).Error; err != nil {
		fail(t, "Workload.SocialPlatform.FeedLimit10", pgErrSummary(err))
		return
	}
	if len(feed) != 2 || feed[0].PostID != "post-3" || feed[0].Handle != "sari_ux" {
		fail(t, "Workload.SocialPlatform.FeedLimit10", fmt.Sprintf("rows=%+v", feed))
		return
	}

	// Atomic like_count + 1 with rollback then commit
	abortLike := errors.New("abort like")
	_ = db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Create(&SPLike{ID: "lk-rb", PostID: "post-3", UserID: "u-1", CreatedAt: baseTS + 400}).Error; err != nil {
			return err
		}
		if err := tx.Model(&SPPost{}).Where("_id = ?", "post-3").Update("like_count", gorm.Expr("like_count + ?", 1)).Error; err != nil {
			return err
		}
		return abortLike
	})
	var p3 SPPost
	if err := db.Where("_id = ?", "post-3").First(&p3).Error; err != nil || p3.LikeCount != 0 {
		fail(t, "Workload.SocialPlatform.LikeRollback", fmt.Sprintf("err=%v post=%+v", err, p3))
		return
	}

	if err := db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Create(&SPLike{ID: "lk-1", PostID: "post-3", UserID: "u-1", CreatedAt: baseTS + 410}).Error; err != nil {
			return err
		}
		return tx.Model(&SPPost{}).Where("_id = ?", "post-3").Update("like_count", gorm.Expr("like_count + ?", 1)).Error
	}); err != nil {
		fail(t, "Workload.SocialPlatform.LikeCommitExpr", pgErrSummary(err))
		return
	}
	if err := db.Model(&SPPost{}).Where("_id = ?", "post-3").Update("like_count", gorm.Expr("like_count + ?", 1)).Error; err != nil {
		fail(t, "Workload.SocialPlatform.LikeIncrement2", pgErrSummary(err))
		return
	}
	if err := db.Where("_id = ?", "post-3").First(&p3).Error; err != nil || p3.LikeCount != 2 {
		fail(t, "Workload.SocialPlatform.LikeVerify", fmt.Sprintf("expected 2, err=%v post=%+v", err, p3))
		return
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, like_count FROM sp_posts WHERE _id = 'post-3';")
	if code != http.StatusOK || !strings.Contains(string(raw), "\"like_count\":2") {
		fail(t, "Workload.SocialPlatform.HTTPCrossVerify", fmt.Sprintf("status=%d body=%s", code, string(raw)))
		return
	}
	pass(t, "Workload.SocialPlatform", "typed GORM structs, Feed JOIN+Limit(10), gorm.Expr like_count+1, tx rollback/commit, HTTP cross-verify passed")
}

func TestW60_Workload_Ecommerce(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE ec_products (_id TEXT PRIMARY KEY, sku TEXT NOT NULL, name TEXT NOT NULL, price_cents BIGINT NOT NULL, stock BIGINT NOT NULL, active BOOLEAN NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE ec_orders (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, product_id TEXT NOT NULL, qty BIGINT NOT NULL, total_cents BIGINT NOT NULL, status TEXT NOT NULL);")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		fail(t, "Workload.Ecommerce.Open", pgErrSummary(err))
		return
	}
	defer closeGorm(db)

	if err := db.Create(&ECProduct{ID: "prod-1", SKU: "KB-001", Name: "Mechanical Keyboard", PriceCents: 12000, Stock: 5, Active: true}).Error; err != nil {
		fail(t, "Workload.Ecommerce.SeedProduct", pgErrSummary(err))
		return
	}

	// Commit order with atomic stock decrement via pgx tx + RETURNING
	conn, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), ""))
	if err != nil {
		fail(t, "Workload.Ecommerce.PgxConnect", pgErrSummary(err))
		return
	}
	defer conn.Close(ctx)

	tx, err := conn.Begin(ctx)
	if err != nil {
		fail(t, "Workload.Ecommerce.Begin", pgErrSummary(err))
		return
	}
	var remStock int64
	if err := tx.QueryRow(ctx, "UPDATE ec_products SET stock = stock - $1 WHERE _id = $2 AND stock >= $1 RETURNING stock;", int64(2), "prod-1").Scan(&remStock); err != nil {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.Ecommerce.DecrementReturning", pgErrSummary(err))
		return
	}
	if remStock != 3 {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.Ecommerce.DecrementReturning", fmt.Sprintf("expected remStock=3 got %d", remStock))
		return
	}
	var orderID int64
	if err := tx.QueryRow(ctx, "INSERT INTO ec_orders (product_id, qty, total_cents, status) VALUES ($1, $2, $3, $4) RETURNING id;", "prod-1", int64(2), int64(24000), "confirmed").Scan(&orderID); err != nil {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.Ecommerce.InsertOrderReturning", pgErrSummary(err))
		return
	}
	if err := tx.Commit(ctx); err != nil {
		fail(t, "Workload.Ecommerce.Commit", pgErrSummary(err))
		return
	}

	// Insufficient stock rollback path: order qty=10 when stock=3
	tx2, err := conn.Begin(ctx)
	if err != nil {
		fail(t, "Workload.Ecommerce.InsufficientBegin", pgErrSummary(err))
		return
	}
	var dummyStock int64
	insErr := tx2.QueryRow(ctx, "UPDATE ec_products SET stock = stock - $1 WHERE _id = $2 AND stock >= $1 RETURNING stock;", int64(10), "prod-1").Scan(&dummyStock)
	_ = tx2.Rollback(ctx)
	if !errors.Is(insErr, pgx.ErrNoRows) {
		fail(t, "Workload.Ecommerce.InsufficientStockCheck", fmt.Sprintf("expected ErrNoRows for stock<qty, got stock=%d err=%v", dummyStock, insErr))
		return
	}

	// Also verify GORM typed ECOrder Create (autoIncrement PK) + gorm.Expr stock decrement
	if err := db.Transaction(func(gtx *gorm.DB) error {
		if err := gtx.Model(&ECProduct{}).Where("_id = ?", "prod-1").Update("stock", gorm.Expr("stock - ?", 1)).Error; err != nil {
			return err
		}
		o := ECOrder{ProductID: "prod-1", Qty: 1, TotalCents: 12000, Status: "confirmed"}
		return gtx.Create(&o).Error
	}); err != nil {
		fail(t, "Workload.Ecommerce.GormOrderTx", pgErrSummary(err))
		return
	}

	var p ECProduct
	var orderCnt int64
	_ = db.Where("_id = ?", "prod-1").First(&p).Error
	_ = db.Model(&ECOrder{}).Count(&orderCnt).Error
	if p.Stock != 2 || orderCnt != 2 {
		fail(t, "Workload.Ecommerce.FinalState", fmt.Sprintf("expected stock=2 orders=2, got stock=%d orders=%d", p.Stock, orderCnt))
		return
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, stock FROM ec_products WHERE _id = 'prod-1';")
	if code != http.StatusOK || !strings.Contains(string(raw), "\"stock\":2") {
		fail(t, "Workload.Ecommerce.HTTPCrossVerify", fmt.Sprintf("status=%d body=%s", code, string(raw)))
		return
	}
	pass(t, "Workload.Ecommerce", fmt.Sprintf("orderID=%d stock 5->3->2, insufficient stock rejected & rolled back, HTTP verified", orderID))
}

func TestW60_Workload_BankingLedger(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	httpMustExec(t, base, tok, "CREATE TABLE bk_accounts (_id TEXT PRIMARY KEY, owner_name TEXT NOT NULL, balance_cents BIGINT NOT NULL, active BOOLEAN NOT NULL);")
	httpMustExec(t, base, tok, "CREATE TABLE bk_transfers (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, from_account TEXT NOT NULL, to_account TEXT NOT NULL, amount_cents BIGINT NOT NULL, memo TEXT NOT NULL);")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		fail(t, "Workload.BankingLedger.Open", pgErrSummary(err))
		return
	}
	defer closeGorm(db)

	if err := db.Create(&BKAccount{ID: "acct-a", OwnerName: "Alice", BalanceCents: 10000, Active: true}).Error; err != nil {
		fail(t, "Workload.BankingLedger.SeedA", pgErrSummary(err))
		return
	}
	if err := db.Create(&BKAccount{ID: "acct-b", OwnerName: "Bob", BalanceCents: 5000, Active: true}).Error; err != nil {
		fail(t, "Workload.BankingLedger.SeedB", pgErrSummary(err))
		return
	}

	conn, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), ""))
	if err != nil {
		fail(t, "Workload.BankingLedger.PgxConnect", pgErrSummary(err))
		return
	}
	defer conn.Close(ctx)

	// 1. Atomic transfer: debit A 2500, credit B 2500, RETURNING both balances + transfer id
	tx, err := conn.Begin(ctx)
	if err != nil {
		fail(t, "Workload.BankingLedger.Begin", pgErrSummary(err))
		return
	}
	var balA, balB, trID int64
	if err := tx.QueryRow(ctx, "UPDATE bk_accounts SET balance_cents = balance_cents - $1 WHERE _id = $2 AND balance_cents >= $1 RETURNING balance_cents;", int64(2500), "acct-a").Scan(&balA); err != nil {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.BankingLedger.DebitReturning", pgErrSummary(err))
		return
	}
	if err := tx.QueryRow(ctx, "UPDATE bk_accounts SET balance_cents = balance_cents + $1 WHERE _id = $2 RETURNING balance_cents;", int64(2500), "acct-b").Scan(&balB); err != nil {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.BankingLedger.CreditReturning", pgErrSummary(err))
		return
	}
	if err := tx.QueryRow(ctx, "INSERT INTO bk_transfers (from_account, to_account, amount_cents, memo) VALUES ($1, $2, $3, $4) RETURNING id;", "acct-a", "acct-b", int64(2500), "invoice-1").Scan(&trID); err != nil {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.BankingLedger.TransferReturning", pgErrSummary(err))
		return
	}
	if balA != 7500 || balB != 7500 || trID <= 0 {
		_ = tx.Rollback(ctx)
		fail(t, "Workload.BankingLedger.TransferValues", fmt.Sprintf("balA=%d balB=%d trID=%d", balA, balB, trID))
		return
	}
	if err := tx.Commit(ctx); err != nil {
		fail(t, "Workload.BankingLedger.Commit", pgErrSummary(err))
		return
	}

	// 2. Rollback transfer after debit (must conserve total 15000)
	txRB, err := conn.Begin(ctx)
	if err != nil {
		fail(t, "Workload.BankingLedger.RbBegin", pgErrSummary(err))
		return
	}
	var rbBalA int64
	if err := txRB.QueryRow(ctx, "UPDATE bk_accounts SET balance_cents = balance_cents - $1 WHERE _id = $2 AND balance_cents >= $1 RETURNING balance_cents;", int64(1000), "acct-a").Scan(&rbBalA); err != nil {
		_ = txRB.Rollback(ctx)
		fail(t, "Workload.BankingLedger.RbDebit", pgErrSummary(err))
		return
	}
	if err := txRB.Rollback(ctx); err != nil {
		fail(t, "Workload.BankingLedger.Rollback", pgErrSummary(err))
		return
	}

	// 3. Verify final balances & conservation
	var a, b BKAccount
	var trCnt int64
	_ = db.Where("_id = ?", "acct-a").First(&a).Error
	_ = db.Where("_id = ?", "acct-b").First(&b).Error
	_ = db.Model(&BKTransfer{}).Count(&trCnt).Error
	if a.BalanceCents != 7500 || b.BalanceCents != 7500 || a.BalanceCents+b.BalanceCents != 15000 || trCnt != 1 {
		fail(t, "Workload.BankingLedger.Conservation", fmt.Sprintf("A=%d B=%d sum=%d transfers=%d", a.BalanceCents, b.BalanceCents, a.BalanceCents+b.BalanceCents, trCnt))
		return
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, balance_cents FROM bk_accounts ORDER BY _id ASC;")
	if code != http.StatusOK || !strings.Contains(string(raw), "7500") {
		fail(t, "Workload.BankingLedger.HTTPCrossVerify", fmt.Sprintf("status=%d body=%s", code, string(raw)))
		return
	}
	pass(t, "Workload.BankingLedger", fmt.Sprintf("transfer id=%d A=7500 B=7500 sum=15000 rollback conserved HTTP verified", trID))
}

// --- Test Group 7: Track E Live PGWire RBAC & Auth Security Controls ---

func TestW60_TrackE_RBACAndAuthSecurity(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerUser(), ownerPass(t))
	vPass := viewerPass(t)

	httpMustExec(t, base, tok, "CREATE TABLE rbac_public (_id TEXT PRIMARY KEY, msg TEXT NOT NULL);")
	httpMustExec(t, base, tok, "INSERT INTO rbac_public (_id, msg) VALUES ('pub-1', 'allowed');")
	httpMustExec(t, base, tok, "CREATE TABLE rbac_secret (_id TEXT PRIMARY KEY, secret_val TEXT NOT NULL);")
	httpMustExec(t, base, tok, "INSERT INTO rbac_secret (_id, secret_val) VALUES ('sec-1', 'top-secret');")

	// 1. Create non-admin read-only user `viewer` via HTTP admin API
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/admin/users", tok, map[string]any{
		"username": "viewer",
		"password": vPass,
		"grants": map[string][]string{
			"rbac_public": {"read"},
		},
	})
	if code != http.StatusCreated {
		fail(t, "TrackE.AdminCreateViewer", fmt.Sprintf("status=%d body=%s", code, string(raw)))
		return
	}
	listCode, listRaw := httpJSON(t, http.MethodGet, base+"/v1/admin/users", tok, nil)
	if listCode != http.StatusOK || !strings.Contains(string(listRaw), `"viewer"`) || !strings.Contains(string(listRaw), `"rbac_public"`) {
		fail(t, "TrackE.AdminListUsers", fmt.Sprintf("status=%d body=%s", listCode, string(listRaw)))
		return
	}
	pass(t, "TrackE.AdminCreateViewer", "created non-admin viewer with read on rbac_public only")

	// 2. Connect via pgx/v5 as `viewer` (Extended & Simple)
	checkViewer := func(modeName, execMode string) {
		conn, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), "viewer", vPass, execMode))
		if err != nil {
			fail(t, "TrackE.Viewer."+modeName+".Connect", pgErrSummary(err))
			return
		}
		defer conn.Close(ctx)

		// Allowed SELECT on rbac_public
		var msg string
		if err := conn.QueryRow(ctx, "SELECT msg FROM rbac_public WHERE _id = 'pub-1';").Scan(&msg); err != nil || msg != "allowed" {
			fail(t, "TrackE.Viewer."+modeName+".AllowedSelect", fmt.Sprintf("msg=%q err=%s", msg, pgErrSummary(err)))
		} else {
			pass(t, "TrackE.Viewer."+modeName+".AllowedSelect", "read msg=allowed")
		}

		// Denied operations (must fail closed with 42501)
		denied := []struct {
			name string
			sql  string
		}{
			{"InsertPublic", "INSERT INTO rbac_public (_id, msg) VALUES ('pub-evil', 'nope');"},
			{"UpdatePublic", "UPDATE rbac_public SET msg = 'hacked' WHERE _id = 'pub-1';"},
			{"DeletePublic", "DELETE FROM rbac_public WHERE _id = 'pub-1';"},
			{"DropPublic", "DROP TABLE rbac_public;"},
			{"SelectSecret", "SELECT secret_val FROM rbac_secret;"},
			{"CreateTable", "CREATE TABLE rbac_evil (_id TEXT PRIMARY KEY);"},
		}
		for _, d := range denied {
			_, derr := conn.Exec(ctx, d.sql)
			if derr == nil {
				fail(t, "TrackE.Viewer."+modeName+".Deny."+d.name, "UNAUTHORIZED statement succeeded!")
			} else {
				sqlstate := pgErrCode(derr)
				if sqlstate != "42501" {
					fail(t, "TrackE.Viewer."+modeName+".Deny."+d.name, fmt.Sprintf("expected SQLSTATE 42501, got %s", pgErrSummary(derr)))
				} else {
					pass(t, "TrackE.Viewer."+modeName+".Deny."+d.name, pgErrSummary(derr))
				}
			}
		}
	}

	checkViewer("Extended", "")
	checkViewer("Simple", "default_query_exec_mode=simple_protocol")

	// 3. Single wrong password check on viewer (must return SQLSTATE 28P01; won't hit max=5 lockout)
	if badV, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), "viewer", "wrong-viewer-pass", "")); err == nil {
		_ = badV.Close(ctx)
		fail(t, "TrackE.Auth.ViewerWrongPassword", "wrong password unexpectedly succeeded")
	} else if pgErrCode(err) != "28P01" {
		fail(t, "TrackE.Auth.ViewerWrongPassword", "expected SQLSTATE 28P01, got "+pgErrSummary(err))
	} else {
		pass(t, "TrackE.Auth.ViewerWrongPassword", pgErrSummary(err))
	}

	// 4. Empty password rejected with SQLSTATE 28P01
	if c, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), ownerUser(), "", "")); err == nil {
		_ = c.Close(ctx)
		fail(t, "TrackE.Auth.EmptyPassword", "empty password unexpectedly succeeded")
	} else if pgErrCode(err) != "28P01" {
		fail(t, "TrackE.Auth.EmptyPassword", "expected SQLSTATE 28P01, got "+pgErrSummary(err))
	} else {
		pass(t, "TrackE.Auth.EmptyPassword", pgErrSummary(err))
	}

	// 5. Unknown username with valid owner password rejected with SQLSTATE 28P01
	if c, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), "ghost_user", ownerPass(t), "")); err == nil {
		_ = c.Close(ctx)
		fail(t, "TrackE.Auth.UnknownUserWithOwnerPass", "unknown user unexpectedly succeeded")
	} else if pgErrCode(err) != "28P01" {
		fail(t, "TrackE.Auth.UnknownUserWithOwnerPass", "expected SQLSTATE 28P01, got "+pgErrSummary(err))
	} else {
		pass(t, "TrackE.Auth.UnknownUserWithOwnerPass", pgErrSummary(err))
	}

	// 6. 20x burst of failed unknown logins does not leak permits/sessions
	for i := 0; i < 20; i++ {
		if c, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), fmt.Sprintf("burst_unknown_%d", i), fmt.Sprintf("bad-%d", i), "")); err == nil {
			_ = c.Close(ctx)
			fail(t, "TrackE.Auth.Burst20x", fmt.Sprintf("iteration %d unexpectedly succeeded", i))
			return
		}
	}
	pool, err := pgxpool.New(ctx, pgDSN(t, ownerPass(t)))
	if err != nil {
		fail(t, "TrackE.Auth.RecoveryAfterBurst", pgErrSummary(err))
	} else {
		defer pool.Close()
		var msg string
		if err := pool.QueryRow(ctx, "SELECT msg FROM rbac_public WHERE _id = 'pub-1';").Scan(&msg); err != nil || msg != "allowed" {
			fail(t, "TrackE.Auth.RecoveryAfterBurst", fmt.Sprintf("msg=%q err=%s", msg, pgErrSummary(err)))
		} else {
			pass(t, "TrackE.Auth.RecoveryAfterBurst", "owner pool query succeeded after 20x burst")
		}
	}

	// 7. Account login throttling (SQLSTATE 53300) on dedicated probe username
	throttled := false
	lastErr := ""
	for i := 0; i < 10; i++ {
		c, err := pgx.Connect(ctx, pgDSNFor(pgAddr(t), "throttle_probe", fmt.Sprintf("wrong-%d", i), ""))
		if err == nil {
			_ = c.Close(ctx)
			fail(t, "TrackE.Auth.Throttle53300", fmt.Sprintf("attempt %d unexpectedly succeeded", i))
			return
		}
		lastErr = pgErrSummary(err)
		if pgErrCode(err) == "53300" || strings.Contains(strings.ToLower(err.Error()), "throttled") {
			throttled = true
			pass(t, "TrackE.Auth.Throttle53300", fmt.Sprintf("triggered on attempt %d: %s", i+1, lastErr))
			break
		}
	}
	if !throttled {
		fail(t, "TrackE.Auth.Throttle53300", "SQLSTATE 53300 did not trigger within 10 failures; last="+lastErr)
	}
}

// pgSeedSimple executes a seed statement over PGWire simple protocol (PG-dialect contextual coercion).
func pgSeedSimple(t *testing.T, ctx context.Context, sql string) {
	t.Helper()
	conn, err := pgx.Connect(ctx, pgDSNMode(t, ownerPass(t), "simple_protocol"))
	if err != nil {
		t.Fatalf("seed connect: %s", pgErrSummary(err))
	}
	defer conn.Close(ctx)
	if _, err := conn.Exec(ctx, sql); err != nil {
		t.Fatalf("seed exec failed: %s | sql=%s", pgErrSummary(err), sql)
	}
}
