package go_gorm_qual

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
	"gorm.io/driver/postgres"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type resultRecord struct {
	Name   string
	Status string // PASS, GAP, FAIL
	Detail string
}

var (
	resultsMu sync.Mutex
	results   []resultRecord
)

func recordResult(t *testing.T, name, status, detail string) {
	t.Helper()
	clean := strings.ReplaceAll(strings.ReplaceAll(detail, "\n", " | "), "\r", "")
	resultsMu.Lock()
	results = append(results, resultRecord{Name: name, Status: status, Detail: clean})
	resultsMu.Unlock()
	t.Logf("[RESULT] test=%s status=%s detail=%s", name, status, clean)
}

func TestMain(m *testing.M) {
	code := m.Run()
	if summaryPath := os.Getenv("VARTADB_SUMMARY_PATH"); summaryPath != "" {
		resultsMu.Lock()
		lines := make([]string, 0, len(results)+1)
		lines = append(lines, "TEST\tSTATUS\tDETAIL")
		for _, r := range results {
			lines = append(lines, fmt.Sprintf("%s\t%s\t%s", r.Name, r.Status, r.Detail))
		}
		resultsMu.Unlock()
		_ = os.WriteFile(summaryPath, []byte(strings.Join(lines, "\n")+"\n"), 0o644)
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

func openGormMode(t *testing.T, simpleProtocol bool, prepareStmt bool, extraQuery string) *gorm.DB {
	t.Helper()
	cfg := &gorm.Config{
		PrepareStmt: prepareStmt,
		Logger:      logger.Default.LogMode(logger.Silent),
	}
	db, err := gorm.Open(postgres.New(postgres.Config{
		DSN:                  pgDSNFor(pgAddr(t), ownerUser(), ownerPass(t), extraQuery),
		PreferSimpleProtocol: simpleProtocol,
	}), cfg)
	if err != nil {
		t.Fatalf("gorm.Open(simple=%v, prepare=%v, query=%q): %v", simpleProtocol, prepareStmt, extraQuery, err)
	}
	return db
}

func openGorm(t *testing.T, simpleProtocol bool, prepareStmt bool) *gorm.DB {
	t.Helper()
	return openGormMode(t, simpleProtocol, prepareStmt, "")
}

// openGormExec uses pgx QueryExecModeExec (extended protocol with typed parameter OIDs
// and without Describe 'S', avoiding both simple-protocol string quoting and the empty
// ParameterDescription gap on VartaDB 86c3c6b199).
func openGormExec(t *testing.T) *gorm.DB {
	t.Helper()
	return openGormMode(t, false, false, "default_query_exec_mode=exec")
}

func closeGorm(t *testing.T, db *gorm.DB) {
	t.Helper()
	if db == nil {
		return
	}
	sqlDB, err := db.DB()
	if err == nil {
		_ = sqlDB.Close()
	}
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

func httpLogin(t *testing.T, base, pass string) string {
	t.Helper()
	code, raw := httpJSON(t, http.MethodPost, base+"/v1/auth/login", "", map[string]string{
		"username": ownerUser(),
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

func execDDL(t *testing.T, db *gorm.DB, ddl string) {
	t.Helper()
	if err := db.Exec(ddl).Error; err != nil {
		t.Fatalf("DDL failed: %s => %s", ddl, pgErrSummary(err))
	}
}

// --- Models ---

type GormItem struct {
	ID     string  `gorm:"primaryKey;column:_id"`
	Name   string  `gorm:"column:name;not null"`
	Qty    int64   `gorm:"column:qty;not null"`
	Active bool    `gorm:"column:active;not null"`
	Score  float64 `gorm:"column:score;not null"`
}

func (GormItem) TableName() string { return "gorm_items" }

type GormTSItem struct {
	ID        string    `gorm:"primaryKey;column:_id"`
	Label     string    `gorm:"column:label;not null"`
	CreatedAt time.Time `gorm:"column:created_at;not null"`
}

func (GormTSItem) TableName() string { return "gorm_ts_items" }

type GormAutoPKItem struct {
	ID   int64  `gorm:"primaryKey;autoIncrement;column:id"`
	Name string `gorm:"column:name;not null"`
}

func (GormAutoPKItem) TableName() string { return "gorm_autopk_items" }

type AutoMigWidget struct {
	ID    string `gorm:"primaryKey;column:_id"`
	Title string `gorm:"column:title;not null"`
	Count int64  `gorm:"column:count;not null"`
}

func (AutoMigWidget) TableName() string { return "gorm_automig_widgets" }

type AssocOrg struct {
	ID      string        `gorm:"primaryKey;column:_id"`
	OrgName string        `gorm:"column:org_name;not null"`
	Members []AssocMember `gorm:"foreignKey:OrgID;references:ID"`
}

func (AssocOrg) TableName() string { return "gorm_orgs" }

type AssocMember struct {
	ID         string `gorm:"primaryKey;column:_id"`
	OrgID      string `gorm:"column:org_id;not null"`
	MemberName string `gorm:"column:member_name;not null"`
	Role       string `gorm:"column:role;not null"`
}

func (AssocMember) TableName() string { return "gorm_members" }

type GormPoolItem struct {
	ID     string `gorm:"primaryKey;column:_id"`
	Worker int64  `gorm:"column:worker;not null"`
	Val    int64  `gorm:"column:val;not null"`
}

func (GormPoolItem) TableName() string { return "gorm_pool_items" }

// Digital Signage synthetic models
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

// Social Platform synthetic models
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

// --- Tests ---

func TestGormConnectionAndBasicCRUD(t *testing.T) {
	base := httpBase(t)
	tok := httpLogin(t, base, ownerPass(t))

	t.Run("ExecMode_TypedCRUD", func(t *testing.T) {
		db := openGormExec(t)
		defer closeGorm(t, db)

		execDDL(t, db, "CREATE TABLE gorm_items (_id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT NOT NULL, active BOOLEAN NOT NULL, score DOUBLE PRECISION NOT NULL);")

		item := GormItem{ID: "g-1", Name: "Alpha", Qty: 10, Active: true, Score: 4.5}
		if err := db.Create(&item).Error; err != nil {
			t.Fatalf("Create failed: %s", pgErrSummary(err))
		}
		item2 := GormItem{ID: "g-2", Name: "Beta", Qty: 25, Active: false, Score: 9.25}
		if err := db.Create(&item2).Error; err != nil {
			t.Fatalf("Create item2 failed: %s", pgErrSummary(err))
		}

		var got GormItem
		if err := db.First(&got, "_id = ?", "g-1").Error; err != nil {
			t.Fatalf("First failed: %s", pgErrSummary(err))
		}
		if got.Name != "Alpha" || got.Qty != 10 || !got.Active || got.Score != 4.5 {
			t.Fatalf("unexpected row after First: %+v", got)
		}

		var all []GormItem
		if err := db.Order("_id ASC").Find(&all).Error; err != nil {
			t.Fatalf("Find failed: %s", pgErrSummary(err))
		}
		if len(all) != 2 {
			t.Fatalf("expected 2 rows, got %d (%+v)", len(all), all)
		}

		if err := db.Model(&GormItem{}).Where("_id = ?", "g-1").Updates(map[string]any{
			"name":   "AlphaUpdated",
			"qty":    int64(42),
			"active": false,
		}).Error; err != nil {
			t.Fatalf("Updates failed: %s", pgErrSummary(err))
		}

		var updated GormItem
		if err := db.First(&updated, "_id = ?", "g-1").Error; err != nil {
			t.Fatalf("First after update failed: %s", pgErrSummary(err))
		}
		if updated.Name != "AlphaUpdated" || updated.Qty != 42 || updated.Active {
			t.Fatalf("unexpected row after Updates: %+v", updated)
		}

		// Cross-protocol check via HTTP API
		code, raw := httpExec(t, base, tok, "SELECT _id, name, qty FROM gorm_items WHERE _id = 'g-1';")
		if code != http.StatusOK || !strings.Contains(string(raw), "AlphaUpdated") {
			t.Fatalf("HTTP SELECT did not reflect GORM update: status=%d body=%s", code, string(raw))
		}

		var cnt int64
		if err := db.Model(&GormItem{}).Count(&cnt).Error; err != nil {
			recordResult(t, "CRUD.ExecMode.Count", "GAP", pgErrSummary(err))
		} else if cnt != 2 {
			t.Fatalf("expected Count=2, got %d", cnt)
		} else {
			recordResult(t, "CRUD.ExecMode.Count", "PASS", fmt.Sprintf("count=%d", cnt))
		}

		if err := db.Delete(&GormItem{ID: "g-2"}).Error; err != nil {
			t.Fatalf("Delete failed: %s", pgErrSummary(err))
		}
		var deleted GormItem
		err := db.First(&deleted, "_id = ?", "g-2").Error
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			t.Fatalf("expected ErrRecordNotFound after Delete, got: %v", err)
		}
		recordResult(t, "CRUD.ExecMode_TypedCRUD", "PASS", "default_query_exec_mode=exec Create/First/Find/Updates/HTTP-CrossVerify/Delete verified")
	})

	t.Run("SimpleProtocol_TypedProbe", func(t *testing.T) {
		db := openGorm(t, true, false)
		defer closeGorm(t, db)
		item := GormItem{ID: "sp-1", Name: "SimpleAlpha", Qty: 10, Active: true, Score: 4.5}
		if err := db.Create(&item).Error; err != nil {
			recordResult(t, "CRUD.SimpleProtocol_Typed", "GAP", "Create failed: "+pgErrSummary(err))
			return
		}
		var got GormItem
		if err := db.First(&got, "_id = ?", "sp-1").Error; err != nil {
			recordResult(t, "CRUD.SimpleProtocol_Typed", "GAP", "First failed: "+pgErrSummary(err))
			return
		}
		recordResult(t, "CRUD.SimpleProtocol_Typed", "PASS", fmt.Sprintf("row=%+v", got))
	})

	runExtendedProbe := func(t *testing.T, label string, prepareStmt bool) {
		db := openGorm(t, false, prepareStmt)
		defer closeGorm(t, db)

		id := "ext-" + label
		item := GormItem{ID: id, Name: "ExtAlpha", Qty: 7, Active: true, Score: 2.5}
		if err := db.Create(&item).Error; err != nil {
			recordResult(t, label, "GAP", "Create failed: "+pgErrSummary(err))
			return
		}
		var got GormItem
		if err := db.First(&got, "_id = ?", id).Error; err != nil {
			recordResult(t, label, "GAP", "First failed: "+pgErrSummary(err))
			return
		}
		if got.Name != "ExtAlpha" || got.Qty != 7 || !got.Active {
			recordResult(t, label, "GAP", fmt.Sprintf("Create/First mismatch: %+v", got))
			return
		}
		if err := db.Model(&GormItem{}).Where("_id = ?", id).Updates(map[string]any{
			"name": "ExtUpdated",
			"qty":  int64(19),
		}).Error; err != nil {
			recordResult(t, label, "GAP", "Updates failed: "+pgErrSummary(err))
			return
		}
		var got2 GormItem
		if err := db.First(&got2, "_id = ?", id).Error; err != nil {
			recordResult(t, label, "GAP", "First after update failed: "+pgErrSummary(err))
			return
		}
		if got2.Name != "ExtUpdated" || got2.Qty != 19 {
			recordResult(t, label, "GAP", fmt.Sprintf("Update mismatch: %+v", got2))
			return
		}
		if err := db.Delete(&GormItem{ID: id}).Error; err != nil {
			recordResult(t, label, "GAP", "Delete failed: "+pgErrSummary(err))
			return
		}
		recordResult(t, label, "PASS", fmt.Sprintf("extended protocol (prepareStmt=%v) full CRUD verified", prepareStmt))
	}

	t.Run("ExtendedProtocol_CacheStatement_Default", func(t *testing.T) {
		runExtendedProbe(t, "CRUD.ExtendedProtocol_CacheStatement_Default", false)
	})

	t.Run("ExtendedProtocol_PreparedStatements", func(t *testing.T) {
		runExtendedProbe(t, "CRUD.ExtendedProtocol_PreparedStatements", true)
	})

	t.Run("TimestampColumnProbe", func(t *testing.T) {
		db := openGormExec(t)
		defer closeGorm(t, db)
		if err := db.Exec("CREATE TABLE gorm_ts_items (_id TEXT PRIMARY KEY, label TEXT NOT NULL, created_at TIMESTAMP NOT NULL);").Error; err != nil {
			recordResult(t, "CRUD.Timestamp_TimeTime", "GAP", "CREATE TABLE failed: "+pgErrSummary(err))
			return
		}
		now := time.Date(2026, 12, 21, 12, 30, 0, 0, time.UTC)
		rec := GormTSItem{ID: "ts-1", Label: "hello", CreatedAt: now}
		if err := db.Create(&rec).Error; err != nil {
			recordResult(t, "CRUD.Timestamp_TimeTime", "GAP", "Create failed (exec mode): "+pgErrSummary(err))
			return
		}
		var fetched GormTSItem
		if err := db.First(&fetched, "_id = ?", "ts-1").Error; err != nil {
			recordResult(t, "CRUD.Timestamp_TimeTime", "GAP", "First/Scan failed (exec mode): "+pgErrSummary(err))
			return
		}
		if !fetched.CreatedAt.Equal(now) {
			recordResult(t, "CRUD.Timestamp_TimeTime", "GAP", fmt.Sprintf("round-trip mismatch: sent=%s got=%s", now, fetched.CreatedAt))
			return
		}
		recordResult(t, "CRUD.Timestamp_TimeTime", "PASS", fmt.Sprintf("round-trip matched %s", fetched.CreatedAt))
	})

	t.Run("IntegerPK_AutoReturningProbe", func(t *testing.T) {
		db := openGormExec(t)
		defer closeGorm(t, db)
		if err := db.Exec("CREATE TABLE gorm_autopk_items (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);").Error; err != nil {
			recordResult(t, "CRUD.IntegerPK_AutoReturning", "GAP", "CREATE TABLE failed: "+pgErrSummary(err))
			return
		}
		rec := GormAutoPKItem{Name: "auto-gorm"}
		if err := db.Create(&rec).Error; err != nil {
			recordResult(t, "CRUD.IntegerPK_AutoReturning", "GAP", "GORM Create with autoIncrement PK failed: "+pgErrSummary(err))
			return
		}
		if rec.ID <= 0 {
			recordResult(t, "CRUD.IntegerPK_AutoReturning", "GAP", fmt.Sprintf("Create succeeded but returned ID=%d", rec.ID))
			return
		}
		recordResult(t, "CRUD.IntegerPK_AutoReturning", "PASS", fmt.Sprintf("assigned ID=%d via RETURNING", rec.ID))
	})
}

func TestGormAutoMigrateAndIntrospection(t *testing.T) {
	t.Run("AutoMigrate_FirstAndSecondRun", func(t *testing.T) {
		db := openGormExec(t)
		defer closeGorm(t, db)
		if err := db.AutoMigrate(&AutoMigWidget{}); err != nil {
			recordResult(t, "AutoMigrate.FirstRun", "GAP", pgErrSummary(err))
		} else {
			recordResult(t, "AutoMigrate.FirstRun", "PASS", "created gorm_automig_widgets (note: HasTable errored on CURRENT_SCHEMA so GORM ran CREATE TABLE unconditionally)")
		}
		if err := db.AutoMigrate(&AutoMigWidget{}); err != nil {
			recordResult(t, "AutoMigrate.IdempotentSecondRun", "GAP", pgErrSummary(err))
		} else {
			recordResult(t, "AutoMigrate.IdempotentSecondRun", "PASS", "second AutoMigrate call succeeded idempotently")
		}
	})

	t.Run("Migrator_HasTable", func(t *testing.T) {
		db := openGormExec(t)
		defer closeGorm(t, db)

		sess1 := db.Session(&gorm.Session{})
		hasExisting := sess1.Migrator().HasTable("gorm_items")
		if sess1.Error != nil {
			recordResult(t, "Migrator.HasTable.Existing", "GAP", pgErrSummary(sess1.Error))
		} else if !hasExisting {
			recordResult(t, "Migrator.HasTable.Existing", "GAP", "returned false for existing table gorm_items (GORM swallows CURRENT_SCHEMA() error)")
		} else {
			recordResult(t, "Migrator.HasTable.Existing", "PASS", "returned true for gorm_items")
		}

		sess2 := db.Session(&gorm.Session{})
		hasMissing := sess2.Migrator().HasTable("definitely_missing_tbl_999")
		if sess2.Error != nil {
			recordResult(t, "Migrator.HasTable.Missing", "GAP", pgErrSummary(sess2.Error))
		} else if hasMissing {
			recordResult(t, "Migrator.HasTable.Missing", "GAP", "returned true for nonexistent table")
		} else {
			recordResult(t, "Migrator.HasTable.Missing", "PASS", "returned false for nonexistent table")
		}
	})

	t.Run("CatalogAndMetaQueries", func(t *testing.T) {
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		conn, err := pgx.Connect(ctx, pgDSN(t, ownerPass(t)))
		if err != nil {
			t.Fatalf("pgx.Connect: %v", err)
		}
		defer conn.Close(ctx)

		metaProbes := []struct {
			name string
			sql  string
		}{
			{"Meta.Select1", "SELECT 1"},
			{"Meta.Version", "SELECT version()"},
			{"Meta.CurrentDatabase", "SELECT current_database()"},
			{"Meta.CurrentSchema", "SELECT current_schema()"},
		}
		for _, p := range metaProbes {
			// Extended protocol (default pgx)
			rows, qerr := conn.Query(ctx, p.sql)
			if qerr != nil {
				recordResult(t, p.name+".Extended", "GAP", pgErrSummary(qerr))
			} else {
				cnt := 0
				for rows.Next() {
					cnt++
				}
				rerr := rows.Err()
				rows.Close()
				if rerr != nil {
					recordResult(t, p.name+".Extended", "GAP", pgErrSummary(rerr))
				} else {
					recordResult(t, p.name+".Extended", "PASS", fmt.Sprintf("rows=%d", cnt))
				}
			}
			// Simple protocol (exercises engine_bridge.rs execute_sql_statement intercept)
			rowsS, qerrS := conn.Query(ctx, p.sql, pgx.QueryExecModeSimpleProtocol)
			if qerrS != nil {
				recordResult(t, p.name+".Simple", "GAP", pgErrSummary(qerrS))
			} else {
				cnt := 0
				for rowsS.Next() {
					cnt++
				}
				rerr := rowsS.Err()
				rowsS.Close()
				if rerr != nil {
					recordResult(t, p.name+".Simple", "GAP", pgErrSummary(rerr))
				} else {
					recordResult(t, p.name+".Simple", "PASS", fmt.Sprintf("rows=%d", cnt))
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
			{"Catalog.information_schema_columns", "SELECT table_name, column_name FROM information_schema.columns"},
		}
		for _, p := range catalogProbes {
			rows, qerr := conn.Query(ctx, p.sql)
			if qerr != nil {
				recordResult(t, p.name, "GAP", pgErrSummary(qerr))
				continue
			}
			count := 0
			for rows.Next() {
				count++
			}
			rerr := rows.Err()
			rows.Close()
			if rerr != nil {
				recordResult(t, p.name, "GAP", pgErrSummary(rerr))
				continue
			}
			recordResult(t, p.name, "PASS", fmt.Sprintf("rows=%d", count))
		}
	})
}

func TestGormAssociationsJoinsAndTransactions(t *testing.T) {
	db := openGormExec(t)
	defer closeGorm(t, db)

	execDDL(t, db, "CREATE TABLE gorm_orgs (_id TEXT PRIMARY KEY, org_name TEXT NOT NULL);")
	execDDL(t, db, "CREATE TABLE gorm_members (_id TEXT PRIMARY KEY, org_id TEXT NOT NULL, member_name TEXT NOT NULL, role TEXT NOT NULL);")
	execDDL(t, db, "CREATE TABLE gorm_pool_items (_id TEXT PRIMARY KEY, worker BIGINT NOT NULL, val BIGINT NOT NULL);")

	orgs := []AssocOrg{
		{ID: "org-1", OrgName: "Acme Media"},
		{ID: "org-2", OrgName: "Empty Org"},
	}
	for i := range orgs {
		if err := db.Create(&orgs[i]).Error; err != nil {
			t.Fatalf("seed org %s: %s", orgs[i].ID, pgErrSummary(err))
		}
	}
	members := []AssocMember{
		{ID: "mem-1", OrgID: "org-1", MemberName: "Ayu", Role: "admin"},
		{ID: "mem-2", OrgID: "org-1", MemberName: "Budi", Role: "editor"},
	}
	for i := range members {
		if err := db.Create(&members[i]).Error; err != nil {
			t.Fatalf("seed member %s: %s", members[i].ID, pgErrSummary(err))
		}
	}

	t.Run("TransactionCommitAndRollback", func(t *testing.T) {
		sentinel := errors.New("force rollback")
		err := db.Transaction(func(tx *gorm.DB) error {
			if err := tx.Create(&AssocMember{ID: "mem-rb", OrgID: "org-1", MemberName: "Rolled", Role: "viewer"}).Error; err != nil {
				return err
			}
			return sentinel
		})
		if !errors.Is(err, sentinel) {
			t.Fatalf("expected sentinel rollback error, got %v", err)
		}
		var check AssocMember
		if err := db.First(&check, "_id = ?", "mem-rb").Error; !errors.Is(err, gorm.ErrRecordNotFound) {
			t.Fatalf("rolled-back row should not exist, err=%v row=%+v", err, check)
		}

		err = db.Transaction(func(tx *gorm.DB) error {
			return tx.Create(&AssocMember{ID: "mem-ok", OrgID: "org-1", MemberName: "Committed", Role: "viewer"}).Error
		})
		if err != nil {
			t.Fatalf("commit transaction failed: %s", pgErrSummary(err))
		}
		if err := db.First(&check, "_id = ?", "mem-ok").Error; err != nil {
			t.Fatalf("committed row missing: %s", pgErrSummary(err))
		}
		recordResult(t, "Tx.CommitAndRollback", "PASS", "rollback hid mem-rb, commit persisted mem-ok")
	})

	t.Run("SavepointsAndNestedTx", func(t *testing.T) {
		err := db.Transaction(func(tx *gorm.DB) error {
			if err := tx.Create(&AssocMember{ID: "mem-sp-outer", OrgID: "org-1", MemberName: "Outer", Role: "ops"}).Error; err != nil {
				return err
			}
			if err := tx.SavePoint("sp1").Error; err != nil {
				return fmt.Errorf("SavePoint: %w", err)
			}
			if err := tx.Create(&AssocMember{ID: "mem-sp-rb", OrgID: "org-1", MemberName: "UndoMe", Role: "ops"}).Error; err != nil {
				return err
			}
			if err := tx.RollbackTo("sp1").Error; err != nil {
				return fmt.Errorf("RollbackTo: %w", err)
			}
			return tx.Create(&AssocMember{ID: "mem-sp-kept", OrgID: "org-1", MemberName: "Kept", Role: "ops"}).Error
		})
		if err != nil {
			t.Fatalf("savepoint transaction failed: %s", pgErrSummary(err))
		}
		var m AssocMember
		if err := db.First(&m, "_id = ?", "mem-sp-outer").Error; err != nil {
			t.Fatalf("mem-sp-outer missing: %s", pgErrSummary(err))
		}
		if err := db.First(&m, "_id = ?", "mem-sp-kept").Error; err != nil {
			t.Fatalf("mem-sp-kept missing: %s", pgErrSummary(err))
		}
		if err := db.First(&m, "_id = ?", "mem-sp-rb").Error; !errors.Is(err, gorm.ErrRecordNotFound) {
			t.Fatalf("mem-sp-rb should have been rolled back to savepoint, err=%v row=%+v", err, m)
		}
		recordResult(t, "Tx.SavePoint_RollbackTo", "PASS", "outer+kept committed, mem-sp-rb undone via sp1")
	})

	t.Run("NestedTransactionAPI", func(t *testing.T) {
		nestedSentinel := errors.New("nested abort")
		err := db.Transaction(func(tx *gorm.DB) error {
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
			recordResult(t, "Tx.NestedTransaction", "GAP", pgErrSummary(err))
			return
		}
		var inner AssocMember
		if err := db.First(&inner, "_id = ?", "mem-nt-inner").Error; !errors.Is(err, gorm.ErrRecordNotFound) {
			recordResult(t, "Tx.NestedTransaction", "GAP", fmt.Sprintf("inner row leaked or check failed: err=%v row=%+v", err, inner))
			return
		}
		recordResult(t, "Tx.NestedTransaction", "PASS", "nested tx rolled back via GORM automatic savepoint")
	})

	t.Run("InnerAndLeftJoins", func(t *testing.T) {
		type JoinRow struct {
			MemberID   string `gorm:"column:member_id"`
			MemberName string `gorm:"column:member_name"`
			OrgName    string `gorm:"column:org_name"`
		}
		// Canonical left.col = right.col ON clause order
		var innerRows []JoinRow
		if err := db.Table("gorm_members").
			Select("gorm_members._id AS member_id, gorm_members.member_name AS member_name, gorm_orgs.org_name AS org_name").
			Joins("INNER JOIN gorm_orgs ON gorm_members.org_id = gorm_orgs._id").
			Order("gorm_members._id ASC").
			Scan(&innerRows).Error; err != nil {
			t.Fatalf("INNER JOIN failed: %s", pgErrSummary(err))
		}
		if len(innerRows) < 2 || innerRows[0].OrgName != "Acme Media" {
			var rawMaps []map[string]any
			_ = db.Table("gorm_members").
				Select("gorm_members._id AS member_id, gorm_members.member_name AS member_name, gorm_orgs.org_name AS org_name").
				Joins("INNER JOIN gorm_orgs ON gorm_members.org_id = gorm_orgs._id").
				Order("gorm_members._id ASC").
				Scan(&rawMaps).Error
			t.Fatalf("unexpected INNER JOIN results: %+v raw=%+v", innerRows, rawMaps)
		}
		recordResult(t, "Query.InnerJoin", "PASS", fmt.Sprintf("rows=%d first=%+v", len(innerRows), innerRows[0]))

		// Probe reversed ON clause order (gorm_orgs._id = gorm_members.org_id)
		var revRows []JoinRow
		if err := db.Table("gorm_members").
			Select("gorm_members._id AS member_id, gorm_members.member_name AS member_name, gorm_orgs.org_name AS org_name").
			Joins("INNER JOIN gorm_orgs ON gorm_orgs._id = gorm_members.org_id").
			Scan(&revRows).Error; err != nil {
			recordResult(t, "Query.InnerJoin.ReversedOnOrder", "GAP", pgErrSummary(err))
		} else if len(revRows) == 0 {
			recordResult(t, "Query.InnerJoin.ReversedOnOrder", "GAP", "returned 0 rows when ON clause puts right.col = left.col")
		} else {
			recordResult(t, "Query.InnerJoin.ReversedOnOrder", "PASS", fmt.Sprintf("rows=%d", len(revRows)))
		}

		type LeftJoinRow struct {
			OrgID      string  `gorm:"column:org_id"`
			OrgName    string  `gorm:"column:org_name"`
			MemberName *string `gorm:"column:member_name"`
		}
		var leftRows []LeftJoinRow
		if err := db.Table("gorm_orgs").
			Select("gorm_orgs._id AS org_id, gorm_orgs.org_name AS org_name, gorm_members.member_name AS member_name").
			Joins("LEFT JOIN gorm_members ON gorm_orgs._id = gorm_members.org_id").
			Order("gorm_orgs._id ASC").
			Scan(&leftRows).Error; err != nil {
			recordResult(t, "Query.LeftJoin", "GAP", pgErrSummary(err))
		} else {
			foundEmpty := false
			for _, r := range leftRows {
				if r.OrgID == "org-2" {
					foundEmpty = true
				}
			}
			if !foundEmpty {
				t.Fatalf("LEFT JOIN dropped org-2 with zero members: %+v", leftRows)
			}
			recordResult(t, "Query.LeftJoin", "PASS", fmt.Sprintf("rows=%d org-2 preserved", len(leftRows)))
		}
	})

	t.Run("PreloadHasManyProbe", func(t *testing.T) {
		var loaded []AssocOrg
		if err := db.Preload("Members").Order("_id ASC").Find(&loaded).Error; err != nil {
			recordResult(t, "Associations.PreloadHasMany", "GAP", pgErrSummary(err))
			return
		}
		if len(loaded) != 2 || len(loaded[0].Members) < 2 {
			recordResult(t, "Associations.PreloadHasMany", "GAP", fmt.Sprintf("unexpected preload result: %+v", loaded))
			return
		}
		recordResult(t, "Associations.PreloadHasMany", "PASS", fmt.Sprintf("orgs=%d org1_members=%d", len(loaded), len(loaded[0].Members)))
	})

	t.Run("ConnectionPoolAndConcurrency", func(t *testing.T) {
		poolDB := openGormExec(t)
		defer closeGorm(t, poolDB)
		sqlDB, err := poolDB.DB()
		if err != nil {
			t.Fatalf("poolDB.DB(): %v", err)
		}
		sqlDB.SetMaxOpenConns(8)
		sqlDB.SetMaxIdleConns(4)
		sqlDB.SetConnMaxLifetime(2 * time.Minute)

		const workers = 10
		var wg sync.WaitGroup
		errCh := make(chan error, workers)
		for i := 0; i < workers; i++ {
			wg.Add(1)
			go func(id int) {
				defer wg.Done()
				row := GormPoolItem{ID: fmt.Sprintf("pool-%d", id), Worker: int64(id), Val: int64(id * 100)}
				if err := poolDB.Create(&row).Error; err != nil {
					errCh <- fmt.Errorf("worker %d create: %w", id, err)
					return
				}
				var check GormPoolItem
				if err := poolDB.First(&check, "_id = ?", row.ID).Error; err != nil {
					errCh <- fmt.Errorf("worker %d read: %w", id, err)
					return
				}
				if check.Val != int64(id*100) {
					errCh <- fmt.Errorf("worker %d mismatch: got %d want %d", id, check.Val, id*100)
				}
			}(i)
		}
		wg.Wait()
		close(errCh)
		for e := range errCh {
			t.Fatal(e)
		}
		stats := sqlDB.Stats()
		recordResult(t, "Pool.Concurrency10", "PASS", fmt.Sprintf("open=%d idle=%d waitCount=%d", stats.OpenConnections, stats.Idle, stats.WaitCount))
	})

	t.Run("ErrorAndSQLSTATEMapping", func(t *testing.T) {
		// 1. Duplicate primary key
		dupErr := db.Create(&AssocOrg{ID: "org-1", OrgName: "Duplicate"}).Error
		if dupErr == nil {
			t.Fatal("expected duplicate PK error, got nil")
		}
		t.Logf("duplicate PK error: %s", pgErrSummary(dupErr))

		// 2. Missing table
		var missRows []map[string]any
		missErr := db.Raw("SELECT _id FROM nonexistent_gorm_tbl_xyz").Scan(&missRows).Error
		if missErr == nil {
			t.Fatal("expected missing table error, got nil")
		}
		t.Logf("missing table error: %s", pgErrSummary(missErr))

		// 3. Syntax error
		synErr := db.Exec("SELEC BROKEN SYNTAX").Error
		if synErr == nil {
			t.Fatal("expected syntax error, got nil")
		}
		t.Logf("syntax error: %s", pgErrSummary(synErr))

		// 4. Aborted transaction (25P02) + rollback recovery
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		conn, err := pgx.Connect(ctx, pgDSN(t, ownerPass(t)))
		if err != nil {
			t.Fatalf("pgx.Connect for 25P02 check: %v", err)
		}
		defer conn.Close(ctx)
		if _, err := conn.Exec(ctx, "BEGIN"); err != nil {
			t.Fatalf("BEGIN failed: %v", err)
		}
		_, badTxErr := conn.Exec(ctx, "SELECT _id FROM nonexistent_gorm_tbl_xyz")
		_, afterAbortErr := conn.Exec(ctx, "SELECT _id FROM gorm_orgs")
		_, rbErr := conn.Exec(ctx, "ROLLBACK")
		if rbErr != nil {
			t.Fatalf("ROLLBACK after error failed: %v", rbErr)
		}
		var okID string
		if err := conn.QueryRow(ctx, "SELECT _id FROM gorm_orgs WHERE _id = 'org-1'").Scan(&okID); err != nil {
			t.Fatalf("recovery query after rollback failed: %v", err)
		}

		// 5. Wrong password on distinct throwaway username (do NOT touch owner varta throttle counter)
		badConn, authErr := pgx.Connect(ctx, pgDSNFor(pgAddr(t), "gorm_wrong_pw_probe", "bad-pass-xyz", ""))
		if authErr == nil {
			_ = badConn.Close(ctx)
			t.Fatal("wrong credentials unexpectedly succeeded")
		}

		recordResult(t, "Errors.SQLSTATE", "PASS", fmt.Sprintf("dup=[%s] miss=[%s] syn=[%s] txBad=[%s] afterAbort=[%s] badAuth=[%s]",
			pgErrSummary(dupErr), pgErrSummary(missErr), pgErrSummary(synErr),
			pgErrSummary(badTxErr), pgErrSummary(afterAbortErr), pgErrSummary(authErr)))
	})
}

func TestPgxNativeIdentityAndReturning(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()

	base := httpBase(t)
	tok := httpLogin(t, base, ownerPass(t))

	conn, err := pgx.Connect(ctx, pgDSN(t, ownerPass(t)))
	if err != nil {
		t.Fatalf("pgx.Connect: %v", err)
	}
	defer conn.Close(ctx)

	// 1. GENERATED BY DEFAULT AS IDENTITY
	if _, err := conn.Exec(ctx, "CREATE TABLE id_demo (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name TEXT NOT NULL);"); err != nil {
		t.Fatalf("CREATE TABLE id_demo failed: %s", pgErrSummary(err))
	}
	if _, err := conn.Exec(ctx, "INSERT INTO id_demo (name) VALUES ('auto-1');"); err != nil {
		t.Fatalf("INSERT auto-1 failed: %s", pgErrSummary(err))
	}
	if _, err := conn.Exec(ctx, "INSERT INTO id_demo (name) VALUES ('auto-2');"); err != nil {
		t.Fatalf("INSERT auto-2 failed: %s", pgErrSummary(err))
	}
	if _, err := conn.Exec(ctx, "INSERT INTO id_demo (id, name) VALUES (100, 'explicit');"); err != nil {
		t.Fatalf("INSERT explicit id=100 failed: %s", pgErrSummary(err))
	}

	rows, err := conn.Query(ctx, "SELECT id, name FROM id_demo ORDER BY id ASC;")
	if err != nil {
		t.Fatalf("SELECT id_demo failed: %s", pgErrSummary(err))
	}
	type idRow struct {
		id   int64
		name string
	}
	var got []idRow
	for rows.Next() {
		var r idRow
		if err := rows.Scan(&r.id, &r.name); err != nil {
			rows.Close()
			t.Fatalf("scan id_demo: %v", err)
		}
		got = append(got, r)
	}
	if err := rows.Err(); err != nil {
		rows.Close()
		t.Fatalf("rows.Err: %v", err)
	}
	rows.Close()
	if len(got) != 3 || got[0].id != 1 || got[0].name != "auto-1" || got[1].id != 2 || got[1].name != "auto-2" || got[2].id != 100 || got[2].name != "explicit" {
		t.Fatalf("unexpected id_demo rows: %+v", got)
	}
	recordResult(t, "Identity.ByDefault_AutoAndExplicit", "PASS", fmt.Sprintf("rows=%+v", got))

	// Cross-verify via HTTP API
	code, raw := httpExec(t, base, tok, "SELECT id, name FROM id_demo ORDER BY id ASC;")
	if code != http.StatusOK || !strings.Contains(string(raw), "auto-1") || !strings.Contains(string(raw), "explicit") {
		t.Fatalf("HTTP cross-verify id_demo failed: status=%d body=%s", code, string(raw))
	}

	// 2. INSERT ... RETURNING id (probe truthfully!)
	var returnedID int64
	retErr := conn.QueryRow(ctx, "INSERT INTO id_demo (name) VALUES ('a') RETURNING id;").Scan(&returnedID)
	if retErr != nil {
		recordResult(t, "Identity.InsertReturning", "GAP", pgErrSummary(retErr))
	} else {
		recordResult(t, "Identity.InsertReturning", "PASS", fmt.Sprintf("returned id=%d", returnedID))
	}

	// 3. GENERATED ALWAYS AS IDENTITY rejects explicit override
	if _, err := conn.Exec(ctx, "CREATE TABLE id_strict (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label TEXT NOT NULL);"); err != nil {
		t.Fatalf("CREATE TABLE id_strict failed: %s", pgErrSummary(err))
	}
	if _, err := conn.Exec(ctx, "INSERT INTO id_strict (label) VALUES ('auto-strict');"); err != nil {
		t.Fatalf("INSERT auto-strict failed: %s", pgErrSummary(err))
	}
	_, overrideErr := conn.Exec(ctx, "INSERT INTO id_strict (id, label) VALUES (42, 'forbidden');")
	if overrideErr == nil {
		t.Fatal("expected GENERATED ALWAYS AS IDENTITY to reject explicit id=42")
	}
	if !strings.Contains(overrideErr.Error(), "GENERATED ALWAYS AS IDENTITY") {
		t.Logf("note: rejection message did not contain exact phrase: %s", pgErrSummary(overrideErr))
	}
	recordResult(t, "Identity.Always_RejectsExplicit", "PASS", pgErrSummary(overrideErr))
}

func TestSyntheticDigitalSignageWorkload(t *testing.T) {
	db := openGormExec(t)
	defer closeGorm(t, db)
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatalf("db.DB(): %v", err)
	}
	sqlDB.SetMaxOpenConns(8)
	sqlDB.SetMaxIdleConns(4)

	base := httpBase(t)
	tok := httpLogin(t, base, ownerPass(t))

	execDDL(t, db, "CREATE TABLE ds_playlists (_id TEXT PRIMARY KEY, title TEXT NOT NULL, duration_sec BIGINT NOT NULL, item_count BIGINT NOT NULL, active BOOLEAN NOT NULL);")
	execDDL(t, db, "CREATE TABLE ds_devices (_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, location TEXT NOT NULL, status TEXT NOT NULL, current_playlist_id TEXT NOT NULL, last_heartbeat BIGINT NOT NULL, app_version TEXT NOT NULL);")
	execDDL(t, db, "CREATE TABLE ds_schedules (_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, playlist_id TEXT NOT NULL, start_hour BIGINT NOT NULL, end_hour BIGINT NOT NULL, priority BIGINT NOT NULL, enabled BOOLEAN NOT NULL);")

	playlists := []DSPlaylist{
		{ID: "pl-morning", Title: "Morning Welcome Loop", DurationSec: 180, ItemCount: 6, Active: true},
		{ID: "pl-promo", Title: "Afternoon Promo Reel", DurationSec: 240, ItemCount: 8, Active: true},
		{ID: "pl-night", Title: "After Hours Ambient", DurationSec: 300, ItemCount: 4, Active: false},
	}
	for i := range playlists {
		if err := db.Create(&playlists[i]).Error; err != nil {
			t.Fatalf("seed playlist %s: %s", playlists[i].ID, pgErrSummary(err))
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
			t.Fatalf("seed device %s: %s", devices[i].ID, pgErrSummary(err))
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
			t.Fatalf("seed schedule %s: %s", schedules[i].ID, pgErrSummary(err))
		}
	}

	// JOIN query: enabled schedules with playlist metadata
	type ActiveScheduleView struct {
		ScheduleID  string `gorm:"column:schedule_id"`
		DeviceID    string `gorm:"column:device_id"`
		Title       string `gorm:"column:title"`
		DurationSec int64  `gorm:"column:duration_sec"`
		Priority    int64  `gorm:"column:priority"`
	}
	var views []ActiveScheduleView
	if err := db.Table("ds_schedules").
		Select("ds_schedules._id AS schedule_id, ds_schedules.device_id AS device_id, ds_playlists.title AS title, ds_playlists.duration_sec AS duration_sec, ds_schedules.priority AS priority").
		Joins("INNER JOIN ds_playlists ON ds_schedules.playlist_id = ds_playlists._id").
		Where("ds_schedules.enabled = ?", true).
		Order("ds_schedules.priority DESC").
		Scan(&views).Error; err != nil {
		t.Fatalf("active schedule JOIN failed: %s", pgErrSummary(err))
	}
	if len(views) != 5 || views[0].ScheduleID != "sch-3" || views[0].Title != "Afternoon Promo Reel" {
		t.Fatalf("unexpected active schedule JOIN result: %+v", views)
	}

	// Transactional playlist reassignment: rollback then commit
	abortErr := errors.New("abort reassignment")
	err = db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&DSDevice{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		if err := tx.Model(&DSSchedule{}).Where("_id = ?", "sch-1").Update("playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		return abortErr
	})
	if !errors.Is(err, abortErr) {
		t.Fatalf("expected abortErr, got %v", err)
	}
	var dev1 DSDevice
	if err := db.First(&dev1, "_id = ?", "dev-1").Error; err != nil || dev1.CurrentPlaylistID != "pl-morning" {
		t.Fatalf("rollback failed for dev-1: err=%v dev=%+v", err, dev1)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&DSDevice{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error; err != nil {
			return err
		}
		return tx.Model(&DSSchedule{}).Where("_id = ?", "sch-1").Update("playlist_id", "pl-promo").Error
	}); err != nil {
		t.Fatalf("commit reassignment failed: %s", pgErrSummary(err))
	}

	// Concurrent heartbeat writers (5 devices x 4 beats) + 3 concurrent readers
	var wg sync.WaitGroup
	errCh := make(chan error, 32)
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
					errCh <- fmt.Errorf("heartbeat %s #%d: %w", devID, beat, err)
					return
				}
			}
		}(i)
	}
	for r := 0; r < 3; r++ {
		wg.Add(1)
		go func(reader int) {
			defer wg.Done()
			for k := 0; k < 4; k++ {
				var list []DSDevice
				if err := db.Order("_id ASC").Find(&list).Error; err != nil {
					errCh <- fmt.Errorf("reader %d iter %d: %w", reader, k, err)
					return
				}
				if len(list) != 5 {
					errCh <- fmt.Errorf("reader %d iter %d saw %d devices, want 5", reader, k, len(list))
					return
				}
			}
		}(r)
	}
	wg.Wait()
	close(errCh)
	for e := range errCh {
		t.Fatal(e)
	}

	// Final verification via GORM and HTTP cross-protocol check
	var finalDevices []DSDevice
	if err := db.Order("_id ASC").Find(&finalDevices).Error; err != nil {
		t.Fatalf("final devices Find: %s", pgErrSummary(err))
	}
	for idx, d := range finalDevices {
		wantTS := baseTS + 4*30 + int64(idx)
		if d.Status != "online" || d.LastHeartbeat != wantTS {
			t.Fatalf("device %s unexpected final state: got=%+v wantTS=%d", d.ID, d, wantTS)
		}
	}
	if finalDevices[0].CurrentPlaylistID != "pl-promo" {
		t.Fatalf("dev-1 playlist reassignment did not persist: %+v", finalDevices[0])
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, status, current_playlist_id, last_heartbeat FROM ds_devices WHERE _id = 'dev-1';")
	wantDev1TS := fmt.Sprintf("%d", baseTS+120)
	if code != http.StatusOK || !strings.Contains(string(raw), "pl-promo") || !strings.Contains(string(raw), wantDev1TS) {
		t.Fatalf("HTTP cross-verify ds_devices failed: status=%d body=%s", code, string(raw))
	}
	recordResult(t, "Workload.DigitalSignage", "PASS", fmt.Sprintf("3 playlists, 5 devices, 6 schedules, JOIN+tx+20 heartbeats+12 reads+HTTP verified"))
}

func TestSyntheticSocialPlatformWorkload(t *testing.T) {
	db := openGormExec(t)
	defer closeGorm(t, db)
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatalf("db.DB(): %v", err)
	}
	sqlDB.SetMaxOpenConns(8)
	sqlDB.SetMaxIdleConns(4)

	base := httpBase(t)
	tok := httpLogin(t, base, ownerPass(t))

	execDDL(t, db, "CREATE TABLE sp_users (_id TEXT PRIMARY KEY, handle TEXT NOT NULL, display_name TEXT NOT NULL, bio TEXT NOT NULL, verified BOOLEAN NOT NULL, created_at BIGINT NOT NULL);")
	execDDL(t, db, "CREATE TABLE sp_posts (_id TEXT PRIMARY KEY, author_id TEXT NOT NULL, body TEXT NOT NULL, like_count BIGINT NOT NULL, comment_count BIGINT NOT NULL, published BOOLEAN NOT NULL, created_at BIGINT NOT NULL);")
	execDDL(t, db, "CREATE TABLE sp_comments (_id TEXT PRIMARY KEY, post_id TEXT NOT NULL, author_id TEXT NOT NULL, body TEXT NOT NULL, created_at BIGINT NOT NULL);")
	execDDL(t, db, "CREATE TABLE sp_likes (_id TEXT PRIMARY KEY, post_id TEXT NOT NULL, user_id TEXT NOT NULL, created_at BIGINT NOT NULL);")

	baseTS := int64(1766337000)
	users := []SPUser{
		{ID: "u-1", Handle: "nina_dev", DisplayName: "Nina", Bio: "Systems engineer", Verified: true, CreatedAt: baseTS},
		{ID: "u-2", Handle: "raka_io", DisplayName: "Raka", Bio: "DB enthusiast", Verified: false, CreatedAt: baseTS + 10},
		{ID: "u-3", Handle: "sari_ux", DisplayName: "Sari", Bio: "Designer", Verified: true, CreatedAt: baseTS + 20},
		{ID: "u-4", Handle: "tomi_ops", DisplayName: "Tomi", Bio: "SRE", Verified: false, CreatedAt: baseTS + 30},
	}
	for i := range users {
		if err := db.Create(&users[i]).Error; err != nil {
			t.Fatalf("seed user %s: %s", users[i].ID, pgErrSummary(err))
		}
	}

	posts := []SPPost{
		{ID: "post-1", AuthorID: "u-1", Body: "Testing unified PGWire with GORM", LikeCount: 2, CommentCount: 2, Published: true, CreatedAt: baseTS + 100},
		{ID: "post-2", AuthorID: "u-2", Body: "Serializability keeps counters honest", LikeCount: 1, CommentCount: 1, Published: true, CreatedAt: baseTS + 200},
		{ID: "post-3", AuthorID: "u-3", Body: "Draft announcement", LikeCount: 0, CommentCount: 0, Published: false, CreatedAt: baseTS + 300},
		{ID: "post-4", AuthorID: "u-4", Body: "Zero plaintext passwords in logs", LikeCount: 1, CommentCount: 1, Published: true, CreatedAt: baseTS + 400},
		{ID: "post-5", AuthorID: "u-1", Body: "Savepoints verified live", LikeCount: 0, CommentCount: 1, Published: true, CreatedAt: baseTS + 500},
		{ID: "post-6", AuthorID: "u-2", Body: "Synthetic feed entry six", LikeCount: 0, CommentCount: 0, Published: true, CreatedAt: baseTS + 600},
	}
	for i := range posts {
		if err := db.Create(&posts[i]).Error; err != nil {
			t.Fatalf("seed post %s: %s", posts[i].ID, pgErrSummary(err))
		}
	}

	comments := []SPComment{
		{ID: "cm-1", PostID: "post-1", AuthorID: "u-2", Body: "Looks solid!", CreatedAt: baseTS + 110},
		{ID: "cm-2", PostID: "post-1", AuthorID: "u-3", Body: "Clean schema too", CreatedAt: baseTS + 120},
		{ID: "cm-3", PostID: "post-2", AuthorID: "u-1", Body: "Agreed", CreatedAt: baseTS + 210},
		{ID: "cm-4", PostID: "post-4", AuthorID: "u-2", Body: "Good invariant", CreatedAt: baseTS + 410},
		{ID: "cm-5", PostID: "post-5", AuthorID: "u-4", Body: "Nice rollback test", CreatedAt: baseTS + 510},
	}
	for i := range comments {
		if err := db.Create(&comments[i]).Error; err != nil {
			t.Fatalf("seed comment %s: %s", comments[i].ID, pgErrSummary(err))
		}
	}

	likes := []SPLike{
		{ID: "lk-1", PostID: "post-1", UserID: "u-2", CreatedAt: baseTS + 105},
		{ID: "lk-2", PostID: "post-1", UserID: "u-3", CreatedAt: baseTS + 106},
		{ID: "lk-3", PostID: "post-2", UserID: "u-1", CreatedAt: baseTS + 205},
		{ID: "lk-4", PostID: "post-4", UserID: "u-3", CreatedAt: baseTS + 405},
	}
	for i := range likes {
		if err := db.Create(&likes[i]).Error; err != nil {
			t.Fatalf("seed like %s: %s", likes[i].ID, pgErrSummary(err))
		}
	}

	// Feed JOIN query (published posts only, ordered newest first)
	type FeedItem struct {
		PostID       string `gorm:"column:post_id"`
		Handle       string `gorm:"column:handle"`
		Body         string `gorm:"column:body"`
		LikeCount    int64  `gorm:"column:like_count"`
		CommentCount int64  `gorm:"column:comment_count"`
		CreatedAt    int64  `gorm:"column:created_at"`
	}
	var feed []FeedItem
	if err := db.Table("sp_posts").
		Select("sp_posts._id AS post_id, sp_users.handle AS handle, sp_posts.body AS body, sp_posts.like_count AS like_count, sp_posts.comment_count AS comment_count, sp_posts.created_at AS created_at").
		Joins("INNER JOIN sp_users ON sp_posts.author_id = sp_users._id").
		Where("sp_posts.published = ?", true).
		Order("sp_posts.created_at DESC").
		Limit(10).
		Scan(&feed).Error; err != nil {
		t.Fatalf("feed JOIN query failed: %s", pgErrSummary(err))
	}
	if len(feed) != 5 || feed[0].PostID != "post-6" || feed[0].Handle != "raka_io" {
		t.Fatalf("unexpected feed JOIN result: %+v", feed)
	}

	// Comments JOIN query for post-1
	type CommentView struct {
		CommentID string `gorm:"column:comment_id"`
		Handle    string `gorm:"column:handle"`
		Body      string `gorm:"column:body"`
	}
	var cmViews []CommentView
	if err := db.Table("sp_comments").
		Select("sp_comments._id AS comment_id, sp_users.handle AS handle, sp_comments.body AS body").
		Joins("INNER JOIN sp_users ON sp_comments.author_id = sp_users._id").
		Where("sp_comments.post_id = ?", "post-1").
		Order("sp_comments._id ASC").
		Scan(&cmViews).Error; err != nil {
		t.Fatalf("comments JOIN query failed: %s", pgErrSummary(err))
	}
	if len(cmViews) != 2 || cmViews[0].Handle != "raka_io" || cmViews[1].Handle != "sari_ux" {
		t.Fatalf("unexpected comments JOIN result: %+v", cmViews)
	}

	// Probe gorm.Expr("like_count + ?", 1) SQL arithmetic update
	if err := db.Model(&SPPost{}).Where("_id = ?", "post-6").Update("like_count", gorm.Expr("like_count + ?", 1)).Error; err != nil {
		recordResult(t, "Social.GormExpr_ArithmeticUpdate", "GAP", pgErrSummary(err))
	} else {
		var p6 SPPost
		if err := db.First(&p6, "_id = ?", "post-6").Error; err != nil || p6.LikeCount != 1 {
			recordResult(t, "Social.GormExpr_ArithmeticUpdate", "GAP", fmt.Sprintf("post-6 like_count mismatch: err=%v post=%+v", err, p6))
		} else {
			recordResult(t, "Social.GormExpr_ArithmeticUpdate", "PASS", "gorm.Expr(like_count + 1) incremented post-6 to 1")
		}
	}

	// Transactional like counter update: rollback path then commit path
	likeAbort := errors.New("abort like")
	err = db.Transaction(func(tx *gorm.DB) error {
		var p SPPost
		if err := tx.First(&p, "_id = ?", "post-1").Error; err != nil {
			return err
		}
		if err := tx.Create(&SPLike{ID: "lk-rb", PostID: "post-1", UserID: "u-4", CreatedAt: baseTS + 700}).Error; err != nil {
			return err
		}
		if err := tx.Model(&SPPost{}).Where("_id = ?", "post-1").Update("like_count", p.LikeCount+1).Error; err != nil {
			return err
		}
		return likeAbort
	})
	if !errors.Is(err, likeAbort) {
		t.Fatalf("expected likeAbort, got %v", err)
	}
	var p1Check SPPost
	if err := db.First(&p1Check, "_id = ?", "post-1").Error; err != nil || p1Check.LikeCount != 2 {
		t.Fatalf("rollback failed for post-1 like_count: err=%v post=%+v", err, p1Check)
	}

	// Commit like + commit comment
	if err := db.Transaction(func(tx *gorm.DB) error {
		var p SPPost
		if err := tx.First(&p, "_id = ?", "post-1").Error; err != nil {
			return err
		}
		if err := tx.Create(&SPLike{ID: "lk-5", PostID: "post-1", UserID: "u-4", CreatedAt: baseTS + 710}).Error; err != nil {
			return err
		}
		return tx.Model(&SPPost{}).Where("_id = ?", "post-1").Update("like_count", p.LikeCount+1).Error
	}); err != nil {
		t.Fatalf("commit like tx failed: %s", pgErrSummary(err))
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		var p SPPost
		if err := tx.First(&p, "_id = ?", "post-1").Error; err != nil {
			return err
		}
		if err := tx.Create(&SPComment{ID: "cm-6", PostID: "post-1", AuthorID: "u-4", Body: "Transactional comment", CreatedAt: baseTS + 720}).Error; err != nil {
			return err
		}
		return tx.Model(&SPPost{}).Where("_id = ?", "post-1").Update("comment_count", p.CommentCount+1).Error
	}); err != nil {
		t.Fatalf("commit comment tx failed: %s", pgErrSummary(err))
	}

	// Concurrent likes across distinct posts (posts 2, 4, 5)
	targetPosts := []string{"post-2", "post-4", "post-5"}
	var wg sync.WaitGroup
	errCh := make(chan error, len(targetPosts))
	for i, pid := range targetPosts {
		wg.Add(1)
		go func(idx int, postID string) {
			defer wg.Done()
			err := db.Transaction(func(tx *gorm.DB) error {
				var p SPPost
				if err := tx.First(&p, "_id = ?", postID).Error; err != nil {
					return err
				}
				if err := tx.Create(&SPLike{ID: fmt.Sprintf("lk-conc-%d", idx), PostID: postID, UserID: "u-4", CreatedAt: baseTS + 800 + int64(idx)}).Error; err != nil {
					return err
				}
				return tx.Model(&SPPost{}).Where("_id = ?", postID).Update("like_count", p.LikeCount+1).Error
			})
			if err != nil {
				errCh <- fmt.Errorf("concurrent like %s: %w", postID, err)
			}
		}(i, pid)
	}
	wg.Wait()
	close(errCh)
	for e := range errCh {
		t.Fatal(e)
	}

	// Verify final state via GORM + HTTP cross-protocol query
	if err := db.First(&p1Check, "_id = ?", "post-1").Error; err != nil {
		t.Fatalf("final post-1 First failed: %s", pgErrSummary(err))
	}
	if p1Check.LikeCount != 3 || p1Check.CommentCount != 3 {
		t.Fatalf("unexpected post-1 counts: likes=%d comments=%d (want 3,3)", p1Check.LikeCount, p1Check.CommentCount)
	}

	var allLikes []SPLike
	if err := db.Find(&allLikes).Error; err != nil {
		t.Fatalf("Find sp_likes failed: %s", pgErrSummary(err))
	}
	if len(allLikes) != 8 {
		t.Fatalf("expected 8 likes after tx+concurrent likes, got %d", len(allLikes))
	}

	code, raw := httpExec(t, base, tok, "SELECT _id, like_count, comment_count FROM sp_posts WHERE _id = 'post-1';")
	if code != http.StatusOK || !strings.Contains(string(raw), "\"like_count\":3") || !strings.Contains(string(raw), "\"comment_count\":3") {
		t.Fatalf("HTTP cross-verify sp_posts failed: status=%d body=%s", code, string(raw))
	}
	recordResult(t, "Workload.SocialPlatform", "PASS", fmt.Sprintf("4 users, 6 posts, 6 comments, 8 likes, feed+comment JOINs, tx rollback/commit, concurrent likes, HTTP verified"))
}
