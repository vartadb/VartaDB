package live_apps_w64

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"gorm.io/gorm"
)

// --- Synthetic Models (100% synthetic, zero proprietary references) ---

type W64Device struct {
	ID                string `gorm:"primaryKey;column:_id"`
	TenantID          string `gorm:"column:tenant_id;not null"`
	DeviceName        string `gorm:"column:device_name;not null"`
	Status            string `gorm:"column:status;not null"`
	CurrentPlaylistID string `gorm:"column:current_playlist_id;not null"`
	LastHeartbeat     int64  `gorm:"column:last_heartbeat;not null"`
}

func (W64Device) TableName() string { return "w64_ds_devices" }

type W64Playlist struct {
	ID          string `gorm:"primaryKey;column:_id"`
	TenantID    string `gorm:"column:tenant_id;not null"`
	Title       string `gorm:"column:title;not null"`
	DurationSec int64  `gorm:"column:duration_sec;not null"`
	Active      bool   `gorm:"column:active;not null"`
}

func (W64Playlist) TableName() string { return "w64_ds_playlists" }

type W64Content struct {
	ID          string `gorm:"primaryKey;column:_id"`
	TenantID    string `gorm:"column:tenant_id;not null"`
	Title       string `gorm:"column:title;not null"`
	MediaType   string `gorm:"column:media_type;not null"`
	DurationSec int64  `gorm:"column:duration_sec;not null"`
}

func (W64Content) TableName() string { return "w64_ds_content" }

type W64RedirectLink struct {
	ID        string `gorm:"primaryKey;column:_id"`
	TenantID  string `gorm:"column:tenant_id;not null"`
	Slug      string `gorm:"column:slug;not null"`
	TargetURL string `gorm:"column:target_url;not null"`
	Clicks    int64  `gorm:"column:clicks;not null"`
}

func (W64RedirectLink) TableName() string { return "w64_redirect_links" }

type W64PersistRecord struct {
	ID       string `gorm:"primaryKey;column:_id"`
	TenantID string `gorm:"column:tenant_id;not null"`
	Source   string `gorm:"column:source;not null"`
	Seq      int64  `gorm:"column:seq;not null"`
}

func (W64PersistRecord) TableName() string { return "w64_persist_records" }

type W64AutoMigAsset struct {
	ID          string `gorm:"primaryKey;column:_id"`
	TenantID    string `gorm:"column:tenant_id;not null"`
	Title       string `gorm:"column:title;not null"`
	DurationSec int64  `gorm:"column:duration_sec;not null"`
	Active      bool   `gorm:"column:active;not null"`
}

func (W64AutoMigAsset) TableName() string { return "w64_automig_assets" }

type W64AutoMigAutoID struct {
	ID        int64     `gorm:"primaryKey;autoIncrement;column:id"`
	Slug      string    `gorm:"column:slug;uniqueIndex;not null"`
	Clicks    int64     `gorm:"column:clicks;not null"`
	UpdatedAt time.Time `gorm:"column:updated_at;not null"`
}

func (W64AutoMigAutoID) TableName() string { return "w64_automig_autoid" }

// Workload 1: Digital signage scheduling (window overlap & priority queries)
func TestW64_01_DigitalSignageScheduling(t *testing.T) {
	const wID = 1
	const wName = "digital_signage_scheduling"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 6, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_sch_schedules;",
			"DROP TABLE IF EXISTS w64_sch_playlists;",
		},
		[]string{
			"CREATE TABLE w64_sch_playlists (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, title TEXT NOT NULL, duration_sec BIGINT NOT NULL);",
			"CREATE TABLE w64_sch_schedules (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, device_id TEXT NOT NULL, playlist_id TEXT NOT NULL, start_epoch BIGINT NOT NULL, end_epoch BIGINT NOT NULL, priority BIGINT NOT NULL, enabled BOOLEAN NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	const base int64 = 1766500000
	seeds := []struct {
		sql  string
		args []any
	}{
		{"INSERT INTO w64_sch_playlists (_id, tenant_id, title, duration_sec) VALUES ($1, $2, $3, $4)", []any{"pl-base", "tenant-a", "Baseline Loop", int64(120)}},
		{"INSERT INTO w64_sch_playlists (_id, tenant_id, title, duration_sec) VALUES ($1, $2, $3, $4)", []any{"pl-promo", "tenant-a", "Peak Promo", int64(60)}},
		{"INSERT INTO w64_sch_playlists (_id, tenant_id, title, duration_sec) VALUES ($1, $2, $3, $4)", []any{"pl-alert", "tenant-a", "Urgent Notice", int64(30)}},
		{"INSERT INTO w64_sch_playlists (_id, tenant_id, title, duration_sec) VALUES ($1, $2, $3, $4)", []any{"pl-night", "tenant-a", "Night Ambient", int64(300)}},
		// Window [base+0, base+3600) priority 10 (overlaps [1800, 5400))
		{"INSERT INTO w64_sch_schedules (_id, tenant_id, device_id, playlist_id, start_epoch, end_epoch, priority, enabled) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)", []any{"sch-low", "tenant-a", "dev-lobby-1", "pl-base", base, base + 3600, int64(10), true}},
		// Window [base+2400, base+4800) priority 25 (overlaps [1800, 5400), winner)
		{"INSERT INTO w64_sch_schedules (_id, tenant_id, device_id, playlist_id, start_epoch, end_epoch, priority, enabled) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)", []any{"sch-high", "tenant-a", "dev-lobby-1", "pl-promo", base + 2400, base + 4800, int64(25), true}},
		// Window [base+2000, base+3000) priority 99 but disabled (must be excluded)
		{"INSERT INTO w64_sch_schedules (_id, tenant_id, device_id, playlist_id, start_epoch, end_epoch, priority, enabled) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)", []any{"sch-disabled", "tenant-a", "dev-lobby-1", "pl-alert", base + 2000, base + 3000, int64(99), false}},
		// Window [base+5400, base+7200) adjacent half-open boundary (must be excluded)
		{"INSERT INTO w64_sch_schedules (_id, tenant_id, device_id, playlist_id, start_epoch, end_epoch, priority, enabled) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)", []any{"sch-adj", "tenant-a", "dev-lobby-1", "pl-night", base + 5400, base + 7200, int64(50), true}},
		// Window [base+2000, base+4000) on different device (must be excluded)
		{"INSERT INTO w64_sch_schedules (_id, tenant_id, device_id, playlist_id, start_epoch, end_epoch, priority, enabled) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)", []any{"sch-other-dev", "tenant-a", "dev-cafe-2", "pl-alert", base + 2000, base + 4000, int64(80), true}},
	}
	for _, s := range seeds {
		if _, err := pool.Exec(ctx, s.sql, s.args...); err != nil {
			failReq(t, wID, wName, "SeedSchedules", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
	}

	qStart := time.Now()
	rows, err := pool.Query(ctx,
		`SELECT w64_sch_schedules._id, w64_sch_playlists.title, w64_sch_schedules.priority
		 FROM w64_sch_schedules
		 INNER JOIN w64_sch_playlists ON w64_sch_playlists._id = w64_sch_schedules.playlist_id
		 WHERE w64_sch_schedules.device_id = $1
		   AND w64_sch_schedules.enabled = true
		   AND w64_sch_schedules.end_epoch > $2
		   AND w64_sch_schedules.start_epoch < $3
		 ORDER BY w64_sch_schedules.priority DESC, w64_sch_schedules.start_epoch ASC
		 LIMIT 10`,
		"dev-lobby-1", base+1800, base+5400,
	)
	if err != nil {
		failReq(t, wID, wName, "WindowOverlapPriorityQuery", StatusUnsupported, pgErrCode(err), pgErrSummary(err), qStart)
		return
	}
	defer rows.Close()

	type hit struct {
		id       string
		title    string
		priority int64
	}
	var got []hit
	for rows.Next() {
		var h hit
		if serr := rows.Scan(&h.id, &h.title, &h.priority); serr != nil {
			failReq(t, wID, wName, "WindowOverlapPriorityQuery", StatusPartiallySupported, "", serr.Error(), qStart)
			return
		}
		got = append(got, h)
	}
	if rerr := rows.Err(); rerr != nil {
		failReq(t, wID, wName, "WindowOverlapPriorityQuery", StatusPartiallySupported, pgErrCode(rerr), pgErrSummary(rerr), qStart)
		return
	}
	if len(got) != 2 || got[0].id != "sch-high" || got[0].priority != 25 || got[1].id != "sch-low" || got[1].priority != 10 {
		failReq(t, wID, wName, "WindowOverlapPriorityQuery", StatusPartiallySupported, "", fmt.Sprintf("unexpected overlap hits=%+v", got), qStart)
		return
	}
	passReq(t, wID, wName, "WindowOverlapPriorityQuery", fmt.Sprintf("winner=%s(prio=%d), runner_up=%s(prio=%d), excluded disabled/adjacent/other-device", got[0].id, got[0].priority, got[1].id, got[1].priority), qStart)
}

// Workload 2: Device heartbeat & concurrent player telemetry (>= 8 goroutines)
func TestW64_02_DeviceHeartbeatTelemetry(t *testing.T) {
	const wID = 2
	const wName = "device_heartbeat_telemetry"
	const workers = 10
	const beatsPerWorker = 5
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 12, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_hb_telemetry;",
			"DROP TABLE IF EXISTS w64_hb_devices;",
		},
		[]string{
			"CREATE TABLE w64_hb_devices (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status TEXT NOT NULL, last_heartbeat BIGINT NOT NULL, beat_count BIGINT NOT NULL);",
			"CREATE TABLE w64_hb_telemetry (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, device_id TEXT NOT NULL, cpu_pct DOUBLE PRECISION NOT NULL, recorded_at BIGINT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	const baseTS int64 = 1766510000
	for i := 0; i < workers; i++ {
		if _, err := pool.Exec(ctx,
			"INSERT INTO w64_hb_devices (_id, tenant_id, status, last_heartbeat, beat_count) VALUES ($1, $2, $3, $4, $5)",
			fmt.Sprintf("player-%02d", i), "tenant-a", "offline", baseTS, int64(0),
		); err != nil {
			failReq(t, wID, wName, "SeedDevices", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
	}

	runStart := time.Now()
	var wg sync.WaitGroup
	var totalRetries atomic.Int64
	errCh := make(chan error, workers)
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			devID := fmt.Sprintf("player-%02d", idx)
			for beat := int64(1); beat <= beatsPerWorker; beat++ {
				ts := baseTS + beat*30 + int64(idx)
				retries, uerr := retryOnSerialization(8, func() error {
					tx, berr := pool.Begin(ctx)
					if berr != nil {
						return berr
					}
					if _, e1 := tx.Exec(ctx,
						"UPDATE w64_hb_devices SET status = $1, last_heartbeat = $2, beat_count = beat_count + 1 WHERE _id = $3",
						"online", ts, devID,
					); e1 != nil {
						_ = tx.Rollback(ctx)
						return e1
					}
					if _, e2 := tx.Exec(ctx,
						"INSERT INTO w64_hb_telemetry (device_id, cpu_pct, recorded_at) VALUES ($1, $2, $3)",
						devID, 20.5+float64(idx)+float64(beat)*0.25, ts,
					); e2 != nil {
						_ = tx.Rollback(ctx)
						return e2
					}
					return tx.Commit(ctx)
				})
				totalRetries.Add(int64(retries))
				if uerr != nil {
					errCh <- fmt.Errorf("%s beat %d: %w", devID, beat, uerr)
					return
				}
			}
		}(i)
	}
	wg.Wait()
	close(errCh)

	var errs []string
	for e := range errCh {
		errs = append(errs, pgErrSummary(e))
	}
	if len(errs) > 0 {
		failReq(t, wID, wName, "ConcurrentHeartbeats10x5", StatusPartiallySupported, "", strings.Join(errs, "; "), runStart)
		return
	}

	var totalBeats int64
	var onlineCount int64
	if err := pool.QueryRow(ctx, "SELECT COUNT(*), SUM(beat_count) FROM w64_hb_devices WHERE status = 'online'").Scan(&onlineCount, &totalBeats); err != nil {
		failReq(t, wID, wName, "VerifyDeviceSummary", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), runStart)
		return
	}
	var telemetryCount int64
	if err := pool.QueryRow(ctx, "SELECT COUNT(*) FROM w64_hb_telemetry").Scan(&telemetryCount); err != nil {
		failReq(t, wID, wName, "VerifyTelemetryCount", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), runStart)
		return
	}
	const want = int64(workers * beatsPerWorker)
	if onlineCount != workers || totalBeats != want || telemetryCount != want {
		failReq(t, wID, wName, "ConcurrentHeartbeats10x5", StatusPartiallySupported, "",
			fmt.Sprintf("online=%d(want %d) sum_beats=%d(want %d) telemetry=%d(want %d)", onlineCount, workers, totalBeats, want, telemetryCount, want), runStart)
		return
	}
	passReq(t, wID, wName, "ConcurrentHeartbeats10x5",
		fmt.Sprintf("goroutines=%d total_updates=%d telemetry_rows=%d retries_40001=%d", workers, totalBeats, telemetryCount, totalRetries.Load()), runStart)
}

// Workload 3: Content & playlist assignment (FK parity probe + explicit relational lookup & tx reassignment)
func TestW64_03_ContentPlaylistAssignment(t *testing.T) {
	const wID = 3
	const wName = "content_playlist_assignment"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 6, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	// 3a. Probe SQL FOREIGN KEY enforcement (PG expects SQLSTATE 23503 on dangling reference)
	fkStart := time.Now()
	fkErr := execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_fk_probe_items;",
			"DROP TABLE IF EXISTS w64_fk_probe_playlists;",
		},
		[]string{
			"CREATE TABLE w64_fk_probe_playlists (_id TEXT PRIMARY KEY, title TEXT NOT NULL);",
			"CREATE TABLE w64_fk_probe_items (_id TEXT PRIMARY KEY, playlist_id TEXT NOT NULL REFERENCES w64_fk_probe_playlists(_id));",
		},
	)
	if fkErr != nil {
		st := StatusPartiallySupported
		if isUnsupportedSQLState(pgErrCode(fkErr)) {
			st = StatusUnsupported
		}
		recordProbe(t, wID, wName, "ForeignKeyDDLEnforcement", st, pgErrCode(fkErr), fkErr.Error(), fkStart)
	} else {
		_, dangErr := pool.Exec(ctx, "INSERT INTO w64_fk_probe_items (_id, playlist_id) VALUES ('bad-item', 'missing-playlist')")
		if dangErr == nil {
			recordProbe(t, wID, wName, "ForeignKeyDDLEnforcement", StatusPartiallySupported, "",
				"DDL REFERENCES accepted but dangling FK insert unexpectedly succeeded", fkStart)
		} else if code := pgErrCode(dangErr); code == "23503" {
			recordProbe(t, wID, wName, "ForeignKeyDDLEnforcement", StatusImplemented, code, pgErrSummary(dangErr), fkStart)
		} else {
			recordProbe(t, wID, wName, "ForeignKeyDDLEnforcement", StatusPartiallySupported, code,
				"dangling FK rejected with non-23503 SQLSTATE: "+pgErrSummary(dangErr), fkStart)
		}
	}

	// 3b. Core relational assignment & JOIN lookup (INNER + LEFT + GORM tx rollback/commit)
	relStart := time.Now()
	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_ds_devices;",
			"DROP TABLE IF EXISTS w64_ds_playlist_items;",
			"DROP TABLE IF EXISTS w64_ds_content;",
			"DROP TABLE IF EXISTS w64_ds_playlists;",
		},
		[]string{
			"CREATE TABLE w64_ds_playlists (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, title TEXT NOT NULL, duration_sec BIGINT NOT NULL, active BOOLEAN NOT NULL);",
			"CREATE TABLE w64_ds_content (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, title TEXT NOT NULL, media_type TEXT NOT NULL, duration_sec BIGINT NOT NULL);",
			"CREATE TABLE w64_ds_playlist_items (_id TEXT PRIMARY KEY, playlist_id TEXT NOT NULL, content_id TEXT NOT NULL, sort_order BIGINT NOT NULL);",
			"CREATE TABLE w64_ds_devices (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, device_name TEXT NOT NULL, status TEXT NOT NULL, current_playlist_id TEXT NOT NULL, last_heartbeat BIGINT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "RelationalSetup", StatusUnsupported, pgErrCode(err), err.Error(), relStart)
		return
	}

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		failReq(t, wID, wName, "OpenGorm", StatusUnsupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	defer closeGorm(db)

	playlists := []W64Playlist{
		{ID: "pl-main", TenantID: "tenant-a", Title: "Main Lobby Reel", DurationSec: 90, Active: true},
		{ID: "pl-promo", TenantID: "tenant-a", Title: "Seasonal Promo", DurationSec: 45, Active: true},
		{ID: "pl-empty", TenantID: "tenant-a", Title: "Empty Draft", DurationSec: 0, Active: false},
	}
	for i := range playlists {
		if err := db.Create(&playlists[i]).Error; err != nil {
			failReq(t, wID, wName, "SeedPlaylists", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
			return
		}
	}
	contents := []W64Content{
		{ID: "cnt-1", TenantID: "tenant-a", Title: "Welcome Video", MediaType: "mp4", DurationSec: 60},
		{ID: "cnt-2", TenantID: "tenant-a", Title: "Event Banner", MediaType: "png", DurationSec: 30},
	}
	for i := range contents {
		if err := db.Create(&contents[i]).Error; err != nil {
			failReq(t, wID, wName, "SeedContent", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
			return
		}
	}
	if _, err := pool.Exec(ctx, "INSERT INTO w64_ds_playlist_items (_id, playlist_id, content_id, sort_order) VALUES ('pi-1', 'pl-main', 'cnt-1', 1)"); err != nil {
		failReq(t, wID, wName, "SeedPlaylistItems", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	if _, err := pool.Exec(ctx, "INSERT INTO w64_ds_playlist_items (_id, playlist_id, content_id, sort_order) VALUES ('pi-2', 'pl-main', 'cnt-2', 2)"); err != nil {
		failReq(t, wID, wName, "SeedPlaylistItems", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	if err := db.Create(&W64Device{ID: "dev-1", TenantID: "tenant-a", DeviceName: "Lobby Display", Status: "online", CurrentPlaylistID: "pl-main", LastHeartbeat: 1766511000}).Error; err != nil {
		failReq(t, wID, wName, "SeedDevice", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}

	// LEFT JOIN confirms empty playlist is preserved with NULL content_id
	type plJoinRow struct {
		PlaylistID string  `gorm:"column:playlist_id"`
		ContentID  *string `gorm:"column:content_id"`
	}
	var leftRows []plJoinRow
	if err := db.Table("w64_ds_playlists").
		Select("w64_ds_playlists._id AS playlist_id, w64_ds_playlist_items.content_id AS content_id").
		Joins("LEFT JOIN w64_ds_playlist_items ON w64_ds_playlists._id = w64_ds_playlist_items.playlist_id").
		Order("w64_ds_playlists._id ASC").
		Scan(&leftRows).Error; err != nil {
		failReq(t, wID, wName, "PlaylistLeftJoin", StatusUnsupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	// Expect 4 rows: pl-empty (nil), pl-main (cnt-1, cnt-2), pl-promo (nil)
	if len(leftRows) != 4 {
		failReq(t, wID, wName, "PlaylistLeftJoin", StatusPartiallySupported, "", fmt.Sprintf("expected 4 rows, got %+v", leftRows), relStart)
		return
	}

	// INNER JOIN device -> playlist -> items -> content
	type assignedView struct {
		DeviceID     string
		PlaylistName string
		ContentTitle string
		SortOrder    int64
	}
	rows, err := pool.Query(ctx,
		`SELECT w64_ds_devices._id, w64_ds_playlists.title, w64_ds_content.title, w64_ds_playlist_items.sort_order
		 FROM w64_ds_devices
		 INNER JOIN w64_ds_playlists ON w64_ds_playlists._id = w64_ds_devices.current_playlist_id
		 INNER JOIN w64_ds_playlist_items ON w64_ds_playlist_items.playlist_id = w64_ds_playlists._id
		 INNER JOIN w64_ds_content ON w64_ds_content._id = w64_ds_playlist_items.content_id
		 WHERE w64_ds_devices._id = $1
		 ORDER BY w64_ds_playlist_items.sort_order ASC`,
		"dev-1",
	)
	if err != nil {
		failReq(t, wID, wName, "MultiTableJoinLookup", StatusUnsupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	defer rows.Close()
	var assigned []assignedView
	for rows.Next() {
		var v assignedView
		if serr := rows.Scan(&v.DeviceID, &v.PlaylistName, &v.ContentTitle, &v.SortOrder); serr != nil {
			failReq(t, wID, wName, "MultiTableJoinLookup", StatusPartiallySupported, "", serr.Error(), relStart)
			return
		}
		assigned = append(assigned, v)
	}
	if err := rows.Err(); err != nil || len(assigned) != 2 || assigned[0].ContentTitle != "Welcome Video" || assigned[1].ContentTitle != "Event Banner" {
		failReq(t, wID, wName, "MultiTableJoinLookup", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("err=%v rows=%+v", err, assigned), relStart)
		return
	}

	// Transactional playlist reassignment rollback then commit
	abortErr := errors.New("abort reassignment")
	_ = db.Transaction(func(tx *gorm.DB) error {
		if e := tx.Model(&W64Device{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error; e != nil {
			return e
		}
		return abortErr
	})
	var chk W64Device
	if err := db.Where("_id = ?", "dev-1").First(&chk).Error; err != nil || chk.CurrentPlaylistID != "pl-main" {
		failReq(t, wID, wName, "TransactionalReassign", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("rollback leaked: %+v err=%v", chk, err), relStart)
		return
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return tx.Model(&W64Device{}).Where("_id = ?", "dev-1").Update("current_playlist_id", "pl-promo").Error
	}); err != nil {
		failReq(t, wID, wName, "TransactionalReassign", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), relStart)
		return
	}
	passReq(t, wID, wName, "RelationalLookupAndReassign", fmt.Sprintf("left_join_rows=%d multi_join_rows=%d tx_rollback_commit=ok", len(leftRows), len(assigned)), relStart)
}

// Workload 4: Room booking & overlapping reservation checks (transactional conflict detection + concurrent race)
func TestW64_04_RoomBookingOverlap(t *testing.T) {
	const wID = 4
	const wName = "room_booking_overlap"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 12, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_bookings;",
			"DROP TABLE IF EXISTS w64_rooms;",
		},
		[]string{
			"CREATE TABLE w64_rooms (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL, capacity BIGINT NOT NULL);",
			"CREATE TABLE w64_bookings (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, tenant_id TEXT NOT NULL, room_id TEXT NOT NULL, booked_by TEXT NOT NULL, start_epoch BIGINT NOT NULL, end_epoch BIGINT NOT NULL, status TEXT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	if _, err := pool.Exec(ctx, "INSERT INTO w64_rooms (_id, tenant_id, name, capacity) VALUES ('room-a', 'tenant-a', 'Merdeka Room', 12), ('room-race', 'tenant-a', 'Nusantara Room', 8)"); err != nil {
		// Fallback to single-row inserts if multi-row VALUES isn't supported
		_, _ = pool.Exec(ctx, "INSERT INTO w64_rooms (_id, tenant_id, name, capacity) VALUES ('room-a', 'tenant-a', 'Merdeka Room', 12)")
		if _, err2 := pool.Exec(ctx, "INSERT INTO w64_rooms (_id, tenant_id, name, capacity) VALUES ('room-race', 'tenant-a', 'Nusantara Room', 8)"); err2 != nil {
			failReq(t, wID, wName, "SeedRooms", StatusPartiallySupported, pgErrCode(err2), pgErrSummary(err2), start)
			return
		}
		recordProbe(t, wID, wName, "MultiRowValuesInsert", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
	}

	// Probe SELECT ... FOR UPDATE (strictly required on PG16; expected UNSUPPORTED gap on VartaDB RC4)
	fuStart := time.Now()
	if tx, berr := pool.Begin(ctx); berr == nil {
		var rid string
		fuErr := tx.QueryRow(ctx, "SELECT _id FROM w64_rooms WHERE _id = 'room-a' FOR UPDATE").Scan(&rid)
		_ = tx.Rollback(ctx)
		if fuErr != nil {
			st := StatusPartiallySupported
			if isUnsupportedSQLState(pgErrCode(fuErr)) {
				st = StatusUnsupported
			}
			recordProbe(t, wID, wName, "SelectForUpdate", st, pgErrCode(fuErr), pgErrSummary(fuErr), fuStart)
		} else {
			recordProbe(t, wID, wName, "SelectForUpdate", StatusImplemented, "", "SELECT ... FOR UPDATE succeeded", fuStart)
		}
	}

	errConflict := errors.New("booking overlap conflict")
	tryBook := func(roomID, bookedBy string, sEpoch, eEpoch int64) (int, error) {
		return retryOnSerialization(12, func() error {
			tx, berr := pool.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.Serializable})
			if berr != nil {
				return berr
			}
			var overlaps int64
			if qerr := tx.QueryRow(ctx,
				`SELECT COUNT(*) FROM w64_bookings
				 WHERE room_id = $1 AND status = 'confirmed' AND end_epoch > $2 AND start_epoch < $3`,
				roomID, sEpoch, eEpoch,
			).Scan(&overlaps); qerr != nil {
				_ = tx.Rollback(ctx)
				return qerr
			}
			if overlaps > 0 {
				_ = tx.Rollback(ctx)
				return errConflict
			}
			if _, ierr := tx.Exec(ctx,
				`INSERT INTO w64_bookings (tenant_id, room_id, booked_by, start_epoch, end_epoch, status)
				 VALUES ('tenant-a', $1, $2, $3, $4, 'confirmed')`,
				roomID, bookedBy, sEpoch, eEpoch,
			); ierr != nil {
				_ = tx.Rollback(ctx)
				return ierr
			}
			return tx.Commit(ctx)
		})
	}

	const t0 int64 = 1766520000
	detStart := time.Now()
	if _, err := tryBook("room-a", "alice", t0+3600, t0+7200); err != nil {
		failReq(t, wID, wName, "DeterministicOverlapChecks", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), detStart)
		return
	}
	// Seed a cancelled booking in [t0+10800, t0+14400) — future booking over it MUST succeed
	if _, err := pool.Exec(ctx,
		"INSERT INTO w64_bookings (tenant_id, room_id, booked_by, start_epoch, end_epoch, status) VALUES ('tenant-a', 'room-a', 'ghost', $1, $2, 'cancelled')",
		t0+10800, t0+14400,
	); err != nil {
		failReq(t, wID, wName, "SeedCancelledBooking", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), detStart)
		return
	}
	conflicts := []struct {
		name string
		s, e int64
	}{
		{"partial", t0 + 5400, t0 + 9000},
		{"enclosed", t0 + 4200, t0 + 6000},
		{"enclosing", t0 + 1800, t0 + 9000},
	}
	for _, c := range conflicts {
		if _, err := tryBook("room-a", "bob", c.s, c.e); !errors.Is(err, errConflict) {
			failReq(t, wID, wName, "DeterministicOverlapChecks", StatusPartiallySupported, pgErrCode(err),
				fmt.Sprintf("case=%s expected conflict, got err=%v", c.name, err), detStart)
			return
		}
	}
	// Adjacent half-open [t0+7200, t0+10800) and cancelled-overlap [t0+10800, t0+14400) MUST succeed
	if _, err := tryBook("room-a", "carol", t0+7200, t0+10800); err != nil {
		failReq(t, wID, wName, "DeterministicOverlapChecks", StatusPartiallySupported, pgErrCode(err), "adjacent slot failed: "+pgErrSummary(err), detStart)
		return
	}
	if _, err := tryBook("room-a", "dave", t0+10800, t0+14400); err != nil {
		failReq(t, wID, wName, "DeterministicOverlapChecks", StatusPartiallySupported, pgErrCode(err), "cancelled overlap failed: "+pgErrSummary(err), detStart)
		return
	}
	passReq(t, wID, wName, "DeterministicOverlapChecks", "rejected partial/enclosed/enclosing; allowed adjacent and cancelled overlap", detStart)

	// Concurrent 8-goroutine booking race for the exact same window [t0+18000, t0+21600)
	raceStart := time.Now()
	const racers = 8
	var wg sync.WaitGroup
	var winners, rejected, retries atomic.Int64
	errCh := make(chan error, racers)
	for i := 0; i < racers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			r, berr := tryBook("room-race", fmt.Sprintf("racer-%d", idx), t0+18000, t0+21600)
			retries.Add(int64(r))
			if berr == nil {
				winners.Add(1)
			} else if errors.Is(berr, errConflict) {
				rejected.Add(1)
			} else {
				errCh <- fmt.Errorf("racer-%d: %w", idx, berr)
			}
		}(i)
	}
	wg.Wait()
	close(errCh)
	var unexpected []string
	for e := range errCh {
		unexpected = append(unexpected, pgErrSummary(e))
	}
	var confirmed int64
	_ = pool.QueryRow(ctx, "SELECT COUNT(*) FROM w64_bookings WHERE room_id = 'room-race' AND status = 'confirmed'").Scan(&confirmed)
	if len(unexpected) > 0 || winners.Load() != 1 || confirmed != 1 || rejected.Load() != racers-1 {
		failReq(t, wID, wName, "ConcurrentBookingRace8", StatusPartiallySupported, "",
			fmt.Sprintf("winners=%d rejected=%d confirmed=%d retries=%d errs=%v (possible write-skew if >1)",
				winners.Load(), rejected.Load(), confirmed, retries.Load(), unexpected), raceStart)
		return
	}
	passReq(t, wID, wName, "ConcurrentBookingRace8",
		fmt.Sprintf("winners=1 rejected=%d confirmed=1 retries_40001=%d", rejected.Load(), retries.Load()), raceStart)
}

// Workload 5: Unique URL slug creation (unique constraint violation SQLSTATE 23505 check)
func TestW64_05_UniqueURLSlug(t *testing.T) {
	const wID = 5
	const wName = "unique_url_slug"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 12, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{"DROP TABLE IF EXISTS w64_short_links;"},
		[]string{"CREATE TABLE w64_short_links (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, tenant_id TEXT NOT NULL, slug TEXT NOT NULL UNIQUE, target_url TEXT NOT NULL, clicks BIGINT NOT NULL);"},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	uStart := time.Now()
	if _, err := pool.Exec(ctx, "INSERT INTO w64_short_links (tenant_id, slug, target_url, clicks) VALUES ('tenant-a', 'launch-2026', 'https://example.invalid/launch', 0)"); err != nil {
		failReq(t, wID, wName, "InsertInitialSlug", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), uStart)
		return
	}

	// Extended protocol duplicate check
	_, dupExt := pool.Exec(ctx, "INSERT INTO w64_short_links (tenant_id, slug, target_url, clicks) VALUES ($1, $2, $3, 0)", "tenant-a", "launch-2026", "https://example.invalid/dup-ext")
	if dupExt == nil {
		failReq(t, wID, wName, "DuplicateSlugExtended", StatusUnsupported, "", "duplicate slug unexpectedly accepted", uStart)
	} else if code := pgErrCode(dupExt); code != "23505" {
		failReq(t, wID, wName, "DuplicateSlugExtended", StatusPartiallySupported, code, "expected SQLSTATE 23505, got "+pgErrSummary(dupExt), uStart)
	} else {
		passReq(t, wID, wName, "DuplicateSlugExtended", pgErrSummary(dupExt), uStart)
	}

	// Simple protocol duplicate check
	connS, err := pgx.Connect(ctx, pgDSN(t, "default_query_exec_mode=simple_protocol"))
	if err != nil {
		failReq(t, wID, wName, "DuplicateSlugSimple", StatusUnsupported, pgErrCode(err), pgErrSummary(err), uStart)
	} else {
		defer connS.Close(ctx)
		_, dupSimple := connS.Exec(ctx, "INSERT INTO w64_short_links (tenant_id, slug, target_url, clicks) VALUES ('tenant-a', 'launch-2026', 'https://example.invalid/dup-simple', 0)")
		if dupSimple == nil {
			failReq(t, wID, wName, "DuplicateSlugSimple", StatusUnsupported, "", "duplicate slug unexpectedly accepted in simple mode", uStart)
		} else if code := pgErrCode(dupSimple); code != "23505" {
			failReq(t, wID, wName, "DuplicateSlugSimple", StatusPartiallySupported, code, "expected SQLSTATE 23505, got "+pgErrSummary(dupSimple), uStart)
		} else {
			passReq(t, wID, wName, "DuplicateSlugSimple", pgErrSummary(dupSimple), uStart)
		}
	}

	// Distinct slug succeeds
	if _, err := pool.Exec(ctx, "INSERT INTO w64_short_links (tenant_id, slug, target_url, clicks) VALUES ('tenant-a', 'launch-2026-b', 'https://example.invalid/b', 0)"); err != nil {
		failReq(t, wID, wName, "DistinctSlugInsert", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), uStart)
	}

	// Concurrent 8-goroutine duplicate race
	raceStart := time.Now()
	const racers = 8
	var wg sync.WaitGroup
	var winners, dup23505 atomic.Int64
	errCh := make(chan error, racers)
	for i := 0; i < racers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			_, ierr := pool.Exec(ctx,
				"INSERT INTO w64_short_links (tenant_id, slug, target_url, clicks) VALUES ('tenant-a', 'race-slug', $1, 0)",
				fmt.Sprintf("https://example.invalid/r/%d", idx),
			)
			if ierr == nil {
				winners.Add(1)
			} else if pgErrCode(ierr) == "23505" {
				dup23505.Add(1)
			} else {
				errCh <- ierr
			}
		}(i)
	}
	wg.Wait()
	close(errCh)
	var otherErrs []string
	for e := range errCh {
		otherErrs = append(otherErrs, pgErrSummary(e))
	}
	if len(otherErrs) > 0 || winners.Load() != 1 || dup23505.Load() != racers-1 {
		failReq(t, wID, wName, "ConcurrentSlugRace8", StatusPartiallySupported, "",
			fmt.Sprintf("winners=%d dup_23505=%d other_errs=%v", winners.Load(), dup23505.Load(), otherErrs), raceStart)
	} else {
		passReq(t, wID, wName, "ConcurrentSlugRace8", fmt.Sprintf("winners=1 dup_23505=%d", dup23505.Load()), raceStart)
	}

	// Parity probe: CREATE UNIQUE INDEX syntax
	idxStart := time.Now()
	if pErr := execDropAndCreate(t, ctx, pool,
		[]string{"DROP TABLE IF EXISTS w64_uniq_idx_probe;"},
		[]string{"CREATE TABLE w64_uniq_idx_probe (_id TEXT PRIMARY KEY, code TEXT NOT NULL);"},
	); pErr != nil {
		recordProbe(t, wID, wName, "CreateUniqueIndexDDL", StatusPartiallySupported, pgErrCode(pErr), "probe table setup failed: "+pErr.Error(), idxStart)
	} else if _, idxErr := pool.Exec(ctx, "CREATE UNIQUE INDEX idx_w64_uniq_code ON w64_uniq_idx_probe (code)"); idxErr != nil {
		st := StatusPartiallySupported
		if isUnsupportedSQLState(pgErrCode(idxErr)) {
			st = StatusUnsupported
		}
		recordProbe(t, wID, wName, "CreateUniqueIndexDDL", st, pgErrCode(idxErr), pgErrSummary(idxErr), idxStart)
	} else {
		_, _ = pool.Exec(ctx, "INSERT INTO w64_uniq_idx_probe (_id, code) VALUES ('u1', 'ABC')")
		_, dErr := pool.Exec(ctx, "INSERT INTO w64_uniq_idx_probe (_id, code) VALUES ('u2', 'ABC')")
		if dErr == nil {
			recordProbe(t, wID, wName, "CreateUniqueIndexDDL", StatusPartiallySupported, "", "CREATE UNIQUE INDEX accepted but duplicate insert succeeded", idxStart)
		} else if pgErrCode(dErr) == "23505" {
			recordProbe(t, wID, wName, "CreateUniqueIndexDDL", StatusImplemented, "23505", pgErrSummary(dErr), idxStart)
		} else {
			recordProbe(t, wID, wName, "CreateUniqueIndexDDL", StatusPartiallySupported, pgErrCode(dErr), pgErrSummary(dErr), idxStart)
		}
	}
}

// Workload 6: Redirect analytics & concurrent counter updates (UPDATE ... SET clicks = clicks + 1)
func TestW64_06_RedirectAnalyticsCounters(t *testing.T) {
	const wID = 6
	const wName = "redirect_analytics_counters"
	const pgxWorkers = 10
	const pgxUpdatesPerWorker = 5
	const gormWorkers = 8
	const gormUpdatesPerWorker = 3
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 12, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_redirect_events;",
			"DROP TABLE IF EXISTS w64_redirect_links;",
		},
		[]string{
			"CREATE TABLE w64_redirect_links (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, slug TEXT NOT NULL, target_url TEXT NOT NULL, clicks BIGINT NOT NULL);",
			"CREATE TABLE w64_redirect_events (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, link_id TEXT NOT NULL, referrer TEXT NOT NULL, clicked_at BIGINT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	if _, err := pool.Exec(ctx, "INSERT INTO w64_redirect_links (_id, tenant_id, slug, target_url, clicks) VALUES ('lnk-pgx', 'tenant-a', 'docs', 'https://example.invalid/docs', 0)"); err != nil {
		failReq(t, wID, wName, "SeedLinks", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	if _, err := pool.Exec(ctx, "INSERT INTO w64_redirect_links (_id, tenant_id, slug, target_url, clicks) VALUES ('lnk-gorm', 'tenant-a', 'promo', 'https://example.invalid/promo', 0)"); err != nil {
		failReq(t, wID, wName, "SeedLinks", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}

	// 6a. pgxpool concurrent UPDATE clicks = clicks + 1 + event log insert
	pgxStart := time.Now()
	var wg sync.WaitGroup
	var pgxRetries atomic.Int64
	errCh := make(chan error, pgxWorkers)
	for i := 0; i < pgxWorkers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			for j := 0; j < pgxUpdatesPerWorker; j++ {
				r, uerr := retryOnSerialization(25, func() error {
					tx, berr := pool.Begin(ctx)
					if berr != nil {
						return berr
					}
					if _, e1 := tx.Exec(ctx, "UPDATE w64_redirect_links SET clicks = clicks + 1 WHERE _id = $1", "lnk-pgx"); e1 != nil {
						_ = tx.Rollback(ctx)
						return e1
					}
					if _, e2 := tx.Exec(ctx, "INSERT INTO w64_redirect_events (link_id, referrer, clicked_at) VALUES ($1, $2, $3)", "lnk-pgx", fmt.Sprintf("ref-%d", idx), int64(1766530000+idx*10+j)); e2 != nil {
						_ = tx.Rollback(ctx)
						return e2
					}
					return tx.Commit(ctx)
				})
				pgxRetries.Add(int64(r))
				if uerr != nil {
					errCh <- uerr
					return
				}
			}
		}(i)
	}
	wg.Wait()
	close(errCh)
	var pgxErrs []string
	for e := range errCh {
		pgxErrs = append(pgxErrs, pgErrSummary(e))
	}
	if len(pgxErrs) > 0 {
		failReq(t, wID, wName, "PgxConcurrentClickCounters", StatusPartiallySupported, "", strings.Join(pgxErrs, "; "), pgxStart)
		return
	}

	var pgxClicks, eventCount int64
	_ = pool.QueryRow(ctx, "SELECT clicks FROM w64_redirect_links WHERE _id = 'lnk-pgx'").Scan(&pgxClicks)
	_ = pool.QueryRow(ctx, "SELECT COUNT(*) FROM w64_redirect_events WHERE link_id = 'lnk-pgx'").Scan(&eventCount)
	const wantPgx = int64(pgxWorkers * pgxUpdatesPerWorker)
	if pgxClicks != wantPgx || eventCount != wantPgx {
		failReq(t, wID, wName, "PgxConcurrentClickCounters", StatusPartiallySupported, "",
			fmt.Sprintf("clicks=%d(want %d) events=%d(want %d) retries=%d", pgxClicks, wantPgx, eventCount, wantPgx, pgxRetries.Load()), pgxStart)
		return
	}
	passReq(t, wID, wName, "PgxConcurrentClickCounters",
		fmt.Sprintf("clicks=%d events=%d retries_40001=%d", pgxClicks, eventCount, pgxRetries.Load()), pgxStart)

	// 6b. GORM concurrent gorm.Expr("clicks + ?", 1)
	gStart := time.Now()
	db, err := openGormMode(t, false, false, "")
	if err != nil {
		failReq(t, wID, wName, "GormConcurrentClickCounters", StatusUnsupported, pgErrCode(err), pgErrSummary(err), gStart)
		return
	}
	defer closeGorm(db)
	if sqlDB, serr := db.DB(); serr == nil {
		sqlDB.SetMaxOpenConns(8)
		sqlDB.SetMaxIdleConns(4)
	}
	var gwg sync.WaitGroup
	var gRetries atomic.Int64
	gErrCh := make(chan error, gormWorkers)
	for i := 0; i < gormWorkers; i++ {
		gwg.Add(1)
		go func() {
			defer gwg.Done()
			for j := 0; j < gormUpdatesPerWorker; j++ {
				r, uerr := retryOnSerialization(25, func() error {
					return db.Model(&W64RedirectLink{}).Where("_id = ?", "lnk-gorm").Update("clicks", gorm.Expr("clicks + ?", 1)).Error
				})
				gRetries.Add(int64(r))
				if uerr != nil {
					gErrCh <- uerr
					return
				}
			}
		}()
	}
	gwg.Wait()
	close(gErrCh)
	var gErrs []string
	for e := range gErrCh {
		gErrs = append(gErrs, pgErrSummary(e))
	}
	var gormLink W64RedirectLink
	_ = db.Where("_id = ?", "lnk-gorm").First(&gormLink).Error
	var totalClicks int64
	_ = pool.QueryRow(ctx, "SELECT SUM(clicks) FROM w64_redirect_links").Scan(&totalClicks)
	const wantGorm = int64(gormWorkers * gormUpdatesPerWorker)
	if len(gErrs) > 0 || gormLink.Clicks != wantGorm || totalClicks != wantPgx+wantGorm {
		failReq(t, wID, wName, "GormConcurrentClickCounters", StatusPartiallySupported, "",
			fmt.Sprintf("gorm_clicks=%d(want %d) sum_clicks=%d(want %d) retries=%d errs=%v", gormLink.Clicks, wantGorm, totalClicks, wantPgx+wantGorm, gRetries.Load(), gErrs), gStart)
		return
	}
	passReq(t, wID, wName, "GormConcurrentClickCounters",
		fmt.Sprintf("gorm_clicks=%d sum_clicks=%d retries_40001=%d", gormLink.Clicks, totalClicks, gRetries.Load()), gStart)
}

// Workload 7: RBAC & tenant isolation (non-admin denied DDL/DELETE; cross-tenant query returns 0 rows)
func TestW64_07_RBACAndTenantIsolation(t *testing.T) {
	const wID = 7
	const wName = "rbac_tenant_isolation"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 6, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_t7_shared;",
			"DROP TABLE IF EXISTS w64_t7_tenant_b;",
			"DROP TABLE IF EXISTS w64_t7_tenant_a;",
		},
		[]string{
			"CREATE TABLE w64_t7_tenant_a (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, payload TEXT NOT NULL);",
			"CREATE TABLE w64_t7_tenant_b (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, payload TEXT NOT NULL);",
			"CREATE TABLE w64_t7_shared (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, payload TEXT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	seeds := []string{
		"INSERT INTO w64_t7_tenant_a (_id, tenant_id, payload) VALUES ('a-1', 'tenant-a', 'alpha-secret')",
		"INSERT INTO w64_t7_tenant_b (_id, tenant_id, payload) VALUES ('b-1', 'tenant-b', 'beta-secret')",
		"INSERT INTO w64_t7_shared (_id, tenant_id, payload) VALUES ('sa-1', 'tenant-a', 'shared-alpha')",
		"INSERT INTO w64_t7_shared (_id, tenant_id, payload) VALUES ('sb-1', 'tenant-b', 'shared-beta')",
	}
	for _, s := range seeds {
		if _, err := pool.Exec(ctx, s); err != nil {
			failReq(t, wID, wName, "SeedTenantData", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
	}

	const roleName = "w64_tenant_a_user"
	vPass := targetViewerPass()

	if isPostgres() {
		_, _ = pool.Exec(ctx, "DROP POLICY IF EXISTS w64_tenant_iso ON w64_t7_shared")
		_, _ = pool.Exec(ctx, "DROP ROLE IF EXISTS "+roleName)
		if _, err := pool.Exec(ctx, fmt.Sprintf("CREATE ROLE %s LOGIN PASSWORD '%s'", roleName, strings.ReplaceAll(vPass, "'", "''"))); err != nil {
			failReq(t, wID, wName, "SQLCreateRole", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
		if _, err := pool.Exec(ctx, fmt.Sprintf("GRANT SELECT ON w64_t7_tenant_a, w64_t7_shared TO %s", roleName)); err != nil {
			failReq(t, wID, wName, "SQLGrantSelect", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
		if _, err := pool.Exec(ctx, "ALTER TABLE w64_t7_shared ENABLE ROW LEVEL SECURITY"); err != nil {
			failReq(t, wID, wName, "SQLRowLevelSecurity", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
		if _, err := pool.Exec(ctx, "CREATE POLICY w64_tenant_iso ON w64_t7_shared USING (tenant_id = current_setting('app.tenant_id', true))"); err != nil {
			failReq(t, wID, wName, "SQLCreatePolicy", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
			return
		}
		recordProbe(t, wID, wName, "SQLCreateRoleAndRLS", StatusImplemented, "", "PG16 CREATE ROLE + GRANT + ENABLE RLS + CREATE POLICY configured", start)
	} else {
		base := targetHTTPURL(t)
		adminTok := httpLogin(t, base, targetUser(), targetPass(t))
		code, body := httpCreateUser(t, base, adminTok, roleName, vPass, map[string][]string{
			"w64_t7_tenant_a": {"read"},
			"w64_t7_shared":   {"read"},
		})
		if code != http.StatusCreated {
			failReq(t, wID, wName, "AdminCreateNonAdminUser", StatusUnsupported, "", fmt.Sprintf("status=%d body=%s", code, body), start)
			return
		}
		// Honestly probe PostgreSQL-native SQL RBAC / RLS DDL on VartaDB
		probes := []struct {
			name string
			sql  string
		}{
			{"SQLCreateRole", "CREATE ROLE w64_probe_role LOGIN"},
			{"SQLGrantSelect", "GRANT SELECT ON w64_t7_tenant_a TO w64_probe_role"},
			{"SQLRowLevelSecurity", "ALTER TABLE w64_t7_shared ENABLE ROW LEVEL SECURITY"},
			{"SQLCreatePolicy", "CREATE POLICY w64_tenant_iso ON w64_t7_shared USING (tenant_id = 'tenant-a')"},
			{"SQLSetCustomGUC", "SET app.tenant_id = 'tenant-a'"},
		}
		for _, p := range probes {
			pStart := time.Now()
			_, perr := pool.Exec(ctx, p.sql)
			if perr == nil {
				recordProbe(t, wID, wName, p.name, StatusImplemented, "", "accepted: "+p.sql, pStart)
			} else {
				st := StatusPartiallySupported
				if isUnsupportedSQLState(pgErrCode(perr)) {
					st = StatusUnsupported
				}
				recordProbe(t, wID, wName, p.name, st, pgErrCode(perr), pgErrSummary(perr), pStart)
			}
		}
	}

	// Verify non-admin RBAC enforcement over PGWire (Extended & Simple)
	for _, mode := range []struct {
		label string
		extra string
	}{
		{"Extended", ""},
		{"Simple", "default_query_exec_mode=simple_protocol"},
	} {
		mStart := time.Now()
		uConn, err := pgx.Connect(ctx, pgDSNFor(targetPGAddr(t), targetDB(), roleName, vPass, mode.extra))
		if err != nil {
			failReq(t, wID, wName, "NonAdminConnect."+mode.label, StatusUnsupported, pgErrCode(err), pgErrSummary(err), mStart)
			continue
		}
		var payload string
		if err := uConn.QueryRow(ctx, "SELECT payload FROM w64_t7_tenant_a WHERE _id = 'a-1'").Scan(&payload); err != nil || payload != "alpha-secret" {
			failReq(t, wID, wName, "NonAdminAllowedRead."+mode.label, StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("payload=%q err=%s", payload, pgErrSummary(err)), mStart)
		} else {
			passReq(t, wID, wName, "NonAdminAllowedRead."+mode.label, "SELECT on granted tenant-a table succeeded", mStart)
		}

		denied := []struct {
			name string
			sql  string
		}{
			{"CreateTable", "CREATE TABLE w64_evil (_id TEXT PRIMARY KEY)"},
			{"DropTable", "DROP TABLE w64_t7_tenant_a"},
			{"Delete", "DELETE FROM w64_t7_tenant_a WHERE _id = 'a-1'"},
			{"Update", "UPDATE w64_t7_tenant_a SET payload = 'x' WHERE _id = 'a-1'"},
			{"Insert", "INSERT INTO w64_t7_tenant_a (_id, tenant_id, payload) VALUES ('x', 'tenant-a', 'x')"},
			{"CrossTenantTableSelect", "SELECT payload FROM w64_t7_tenant_b"},
		}
		for _, d := range denied {
			dStart := time.Now()
			_, derr := uConn.Exec(ctx, d.sql)
			if derr == nil {
				failReq(t, wID, wName, "Deny."+mode.label+"."+d.name, StatusUnsupported, "", "UNAUTHORIZED statement succeeded!", dStart)
			} else if code := pgErrCode(derr); code != "42501" {
				failReq(t, wID, wName, "Deny."+mode.label+"."+d.name, StatusPartiallySupported, code, "expected 42501, got "+pgErrSummary(derr), dStart)
			} else {
				passReq(t, wID, wName, "Deny."+mode.label+"."+d.name, pgErrSummary(derr), dStart)
			}
		}

		// Cross-tenant query returning 0 rows
		isoStart := time.Now()
		var crossCnt int64
		if err := uConn.QueryRow(ctx, "SELECT COUNT(*) FROM w64_t7_tenant_a WHERE tenant_id = 'tenant-b'").Scan(&crossCnt); err != nil || crossCnt != 0 {
			failReq(t, wID, wName, "CrossTenantZeroRows."+mode.label, StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("count=%d err=%s", crossCnt, pgErrSummary(err)), isoStart)
		} else {
			passReq(t, wID, wName, "CrossTenantZeroRows."+mode.label, "cross-tenant WHERE returned 0 rows", isoStart)
		}

		// On PG16 also verify session-scoped RLS hides tenant-b rows inside shared table
		if isPostgres() && mode.label == "Extended" {
			rlsStart := time.Now()
			if _, err := uConn.Exec(ctx, "SET app.tenant_id = 'tenant-a'"); err != nil {
				failReq(t, wID, wName, "RLSCrossTenantSharedZeroRows", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), rlsStart)
			} else {
				var rlsCross int64
				var rlsOwn int64
				e1 := uConn.QueryRow(ctx, "SELECT COUNT(*) FROM w64_t7_shared WHERE tenant_id = 'tenant-b'").Scan(&rlsCross)
				e2 := uConn.QueryRow(ctx, "SELECT COUNT(*) FROM w64_t7_shared").Scan(&rlsOwn)
				if e1 != nil || e2 != nil || rlsCross != 0 || rlsOwn != 1 {
					failReq(t, wID, wName, "RLSCrossTenantSharedZeroRows", StatusPartiallySupported, "", fmt.Sprintf("cross=%d own=%d e1=%v e2=%v", rlsCross, rlsOwn, e1, e2), rlsStart)
				} else {
					passReq(t, wID, wName, "RLSCrossTenantSharedZeroRows", "RLS enforced: own=1 cross=0", rlsStart)
				}
			}
		}
		_ = uConn.Close(ctx)
	}
}

// Workload 8 (Phase 1): Connection pooling & pre-restart state/security-catalog setup
func TestW64_08_PoolAndRestartRecovery_PreRestart(t *testing.T) {
	const wID = 8
	const wName = "pool_restart_recovery"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 12, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	err = execDropAndCreate(t, ctx, pool,
		[]string{
			"DROP TABLE IF EXISTS w64_persist_secret;",
			"DROP TABLE IF EXISTS w64_persist_records;",
		},
		[]string{
			"CREATE TABLE w64_persist_records (_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, source TEXT NOT NULL, seq BIGINT NOT NULL);",
			"CREATE TABLE w64_persist_secret (_id TEXT PRIMARY KEY, payload TEXT NOT NULL);",
		},
	)
	if err != nil {
		failReq(t, wID, wName, "SchemaSetup", StatusUnsupported, pgErrCode(err), err.Error(), start)
		return
	}

	if _, err := pool.Exec(ctx, "INSERT INTO w64_persist_secret (_id, payload) VALUES ('sec-1', 'keep-private')"); err != nil {
		failReq(t, wID, wName, "SeedSecret", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}

	// Concurrent pgxpool writes/reads (12 workers)
	pStart := time.Now()
	const poolWorkers = 12
	var wg sync.WaitGroup
	errCh := make(chan error, poolWorkers)
	for i := 0; i < poolWorkers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			id := fmt.Sprintf("pool-%02d", idx)
			if _, e := pool.Exec(ctx,
				"INSERT INTO w64_persist_records (_id, tenant_id, source, seq) VALUES ($1, 'tenant-a', 'pgxpool', $2)",
				id, int64(idx),
			); e != nil {
				errCh <- e
				return
			}
			var gotSeq int64
			if e := pool.QueryRow(ctx, "SELECT seq FROM w64_persist_records WHERE _id = $1", id).Scan(&gotSeq); e != nil || gotSeq != int64(idx) {
				errCh <- fmt.Errorf("%s mismatch seq=%d err=%v", id, gotSeq, e)
			}
		}(i)
	}
	wg.Wait()
	close(errCh)
	var pErrs []string
	for e := range errCh {
		pErrs = append(pErrs, pgErrSummary(e))
	}
	if len(pErrs) > 0 {
		failReq(t, wID, wName, "PgxPoolConcurrency12", StatusPartiallySupported, "", strings.Join(pErrs, "; "), pStart)
		return
	}
	passReq(t, wID, wName, "PgxPoolConcurrency12", "12 concurrent pgxpool insert+read workers passed", pStart)

	// GORM pooled writes (4 rows)
	gStart := time.Now()
	db, err := openGormMode(t, false, false, "")
	if err != nil {
		failReq(t, wID, wName, "GormPoolWrites4", StatusUnsupported, pgErrCode(err), pgErrSummary(err), gStart)
		return
	}
	defer closeGorm(db)
	if sqlDB, serr := db.DB(); serr == nil {
		sqlDB.SetMaxOpenConns(8)
		sqlDB.SetMaxIdleConns(4)
	}
	for i := 0; i < 4; i++ {
		rec := W64PersistRecord{ID: fmt.Sprintf("gorm-%02d", i), TenantID: "tenant-a", Source: "gorm", Seq: int64(100 + i)}
		if err := db.Create(&rec).Error; err != nil {
			failReq(t, wID, wName, "GormPoolWrites4", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), gStart)
			return
		}
	}
	passReq(t, wID, wName, "GormPoolWrites4", "4 GORM pooled rows persisted pre-restart", gStart)

	if isPostgres() {
		recordProbe(t, wID, wName, "RestartPersistenceSIGTERM", StatusNotTested, "",
			"PG16 runs as managed GitHub Actions service container; SIGTERM restart tested on VartaDB only", start)
		return
	}

	// VartaDB: seed durable security catalog users before SIGTERM restart
	secStart := time.Now()
	base := targetHTTPURL(t)
	adminTok := httpLogin(t, base, targetUser(), targetPass(t))
	pPass := targetPersistPass()
	if code, body := httpCreateUser(t, base, adminTok, "w64_persist_user", pPass, map[string][]string{
		"w64_persist_records": {"read"},
	}); code != http.StatusCreated {
		failReq(t, wID, wName, "PreRestartSecurityCatalogSeed", StatusUnsupported, "", fmt.Sprintf("create w64_persist_user status=%d body=%s", code, body), secStart)
		return
	}
	if code, body := httpCreateUser(t, base, adminTok, "w64_persist_disabled", pPass, map[string][]string{
		"w64_persist_records": {"read"},
	}); code != http.StatusCreated {
		failReq(t, wID, wName, "PreRestartSecurityCatalogSeed", StatusUnsupported, "", fmt.Sprintf("create w64_persist_disabled status=%d body=%s", code, body), secStart)
		return
	}
	if code, body := httpDisableUser(t, base, adminTok, "w64_persist_disabled"); code != http.StatusOK && code != http.StatusNoContent {
		failReq(t, wID, wName, "PreRestartSecurityCatalogSeed", StatusPartiallySupported, "", fmt.Sprintf("disable status=%d body=%s", code, body), secStart)
		return
	}
	passReq(t, wID, wName, "PreRestartSecurityCatalogSeed", "seeded w64_persist_user (read) and w64_persist_disabled (disabled)", secStart)
}

// Workload 8 (Phase 2): Executed ONLY after SIGTERM graceful stop & restart of VartaDB
func TestW64_08_PoolAndRestartRecovery_PostRestart(t *testing.T) {
	if os.Getenv("RUN_POST_RESTART") != "1" {
		t.Skip("post-restart check runs only in phase 2 after SIGTERM graceful restart of VartaDB")
	}
	const wID = 8
	const wName = "pool_restart_recovery"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 8, "")
	if err != nil {
		failReq(t, wID, wName, "PostRestartDataPersistence", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()

	var cnt int64
	if err := pool.QueryRow(ctx, "SELECT COUNT(*) FROM w64_persist_records").Scan(&cnt); err != nil || cnt != 16 {
		failReq(t, wID, wName, "PostRestartDataPersistence", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("count=%d(want 16) err=%s", cnt, pgErrSummary(err)), start)
		return
	}
	var sec string
	if err := pool.QueryRow(ctx, "SELECT payload FROM w64_persist_secret WHERE _id = 'sec-1'").Scan(&sec); err != nil || sec != "keep-private" {
		failReq(t, wID, wName, "PostRestartDataPersistence", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("sec=%q err=%s", sec, pgErrSummary(err)), start)
		return
	}
	if _, err := pool.Exec(ctx, "INSERT INTO w64_persist_records (_id, tenant_id, source, seq) VALUES ('post-restart-1', 'tenant-a', 'pgxpool', 999)"); err != nil {
		failReq(t, wID, wName, "PostRestartDataPersistence", StatusPartiallySupported, pgErrCode(err), "post-restart insert failed: "+pgErrSummary(err), start)
		return
	}
	passReq(t, wID, wName, "PostRestartDataPersistence", "16 pre-restart rows + secret row preserved and new post-restart write committed", start)

	// GORM read-back after restart
	gStart := time.Now()
	db, err := openGormMode(t, false, false, "")
	if err != nil {
		failReq(t, wID, wName, "PostRestartGormPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), gStart)
	} else {
		defer closeGorm(db)
		var gCnt int64
		if err := db.Model(&W64PersistRecord{}).Count(&gCnt).Error; err != nil || gCnt != 17 {
			failReq(t, wID, wName, "PostRestartGormPool", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("count=%d(want 17) err=%s", gCnt, pgErrSummary(err)), gStart)
		} else {
			passReq(t, wID, wName, "PostRestartGormPool", "GORM pool observed 17 rows post-restart", gStart)
		}
	}

	// Verify durable security catalog preserved across restart
	secStart := time.Now()
	pPass := targetPersistPass()
	uConn, err := pgx.Connect(ctx, pgDSNFor(targetPGAddr(t), targetDB(), "w64_persist_user", pPass, ""))
	if err != nil {
		failReq(t, wID, wName, "PostRestartSecurityCatalog", StatusPartiallySupported, pgErrCode(err), "w64_persist_user login failed: "+pgErrSummary(err), secStart)
		return
	}
	defer uConn.Close(ctx)
	var uCnt int64
	if err := uConn.QueryRow(ctx, "SELECT COUNT(*) FROM w64_persist_records").Scan(&uCnt); err != nil || uCnt != 17 {
		failReq(t, wID, wName, "PostRestartSecurityCatalog", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("user read count=%d err=%s", uCnt, pgErrSummary(err)), secStart)
		return
	}
	if _, derr := uConn.Exec(ctx, "SELECT payload FROM w64_persist_secret"); derr == nil || pgErrCode(derr) != "42501" {
		failReq(t, wID, wName, "PostRestartSecurityCatalog", StatusPartiallySupported, pgErrCode(derr), "expected 42501 on secret table post-restart, got "+pgErrSummary(derr), secStart)
		return
	}
	if dConn, derr := pgx.Connect(ctx, pgDSNFor(targetPGAddr(t), targetDB(), "w64_persist_disabled", pPass, "")); derr == nil {
		_ = dConn.Close(ctx)
		failReq(t, wID, wName, "PostRestartSecurityCatalog", StatusUnsupported, "", "disabled user logged in after restart!", secStart)
		return
	} else if pgErrCode(derr) != "28P01" {
		failReq(t, wID, wName, "PostRestartSecurityCatalog", StatusPartiallySupported, pgErrCode(derr), "expected 28P01 for disabled user post-restart, got "+pgErrSummary(derr), secStart)
		return
	}
	passReq(t, wID, wName, "PostRestartSecurityCatalog", "persisted user grant (read=17, secret=42501) and disabled user (28P01) preserved across SIGTERM restart", secStart)
}

// Workload 9: GORM AutoMigrate & idempotent second execution
func TestW64_09_GORMAutoMigrateIdempotent(t *testing.T) {
	const wID = 9
	const wName = "gorm_automigrate_idempotent"
	start := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	pool, err := openPool(t, ctx, 4, "")
	if err != nil {
		failReq(t, wID, wName, "OpenPool", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer pool.Close()
	_, _ = pool.Exec(ctx, "DROP TABLE IF EXISTS w64_automig_assets;")
	_, _ = pool.Exec(ctx, "DROP TABLE IF EXISTS w64_automig_autoid;")

	db, err := openGormMode(t, false, false, "")
	if err != nil {
		failReq(t, wID, wName, "OpenGorm", StatusUnsupported, pgErrCode(err), pgErrSummary(err), start)
		return
	}
	defer closeGorm(db)

	// Core AutoMigrate (1st + 2nd idempotent run + HasTable + CRUD)
	m1Start := time.Now()
	if err := db.AutoMigrate(&W64AutoMigAsset{}); err != nil {
		failReq(t, wID, wName, "AutoMigrateFirstRun", StatusUnsupported, pgErrCode(err), pgErrSummary(err), m1Start)
		return
	}
	passReq(t, wID, wName, "AutoMigrateFirstRun", "created w64_automig_assets", m1Start)

	m2Start := time.Now()
	if err := db.AutoMigrate(&W64AutoMigAsset{}); err != nil {
		failReq(t, wID, wName, "AutoMigrateSecondIdempotent", StatusPartiallySupported, pgErrCode(err), pgErrSummary(err), m2Start)
		return
	}
	passReq(t, wID, wName, "AutoMigrateSecondIdempotent", "second AutoMigrate call succeeded idempotently", m2Start)

	htStart := time.Now()
	s1 := db.Session(&gorm.Session{})
	hasExisting := s1.Migrator().HasTable(&W64AutoMigAsset{})
	s2 := db.Session(&gorm.Session{})
	hasMissing := s2.Migrator().HasTable("w64_missing_automig_999")
	if s1.Error != nil || s2.Error != nil || !hasExisting || hasMissing {
		failReq(t, wID, wName, "MigratorHasTable", StatusPartiallySupported, "",
			fmt.Sprintf("existing=%t(err=%v) missing=%t(err=%v)", hasExisting, s1.Error, hasMissing, s2.Error), htStart)
		return
	}
	passReq(t, wID, wName, "MigratorHasTable", "existing=true missing=false", htStart)

	crudStart := time.Now()
	asset := W64AutoMigAsset{ID: "asset-1", TenantID: "tenant-a", Title: "Lobby Video", DurationSec: 45, Active: true}
	if err := db.Create(&asset).Error; err != nil {
		failReq(t, wID, wName, "AutoMigrateCRUD", StatusPartiallySupported, pgErrCode(err), "Create: "+pgErrSummary(err), crudStart)
		return
	}
	if err := db.Model(&W64AutoMigAsset{}).Where("_id = ?", "asset-1").Updates(map[string]any{"title": "Lobby Video v2", "duration_sec": int64(60)}).Error; err != nil {
		failReq(t, wID, wName, "AutoMigrateCRUD", StatusPartiallySupported, pgErrCode(err), "Update: "+pgErrSummary(err), crudStart)
		return
	}
	var loaded W64AutoMigAsset
	if err := db.Where("_id = ?", "asset-1").First(&loaded).Error; err != nil || loaded.Title != "Lobby Video v2" || loaded.DurationSec != 60 || !loaded.Active {
		failReq(t, wID, wName, "AutoMigrateCRUD", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("First mismatch: %+v err=%v", loaded, err), crudStart)
		return
	}
	if err := db.Where("_id = ?", "asset-1").Delete(&W64AutoMigAsset{}).Error; err != nil {
		failReq(t, wID, wName, "AutoMigrateCRUD", StatusPartiallySupported, pgErrCode(err), "Delete: "+pgErrSummary(err), crudStart)
		return
	}
	passReq(t, wID, wName, "AutoMigrateCRUD", "Create/Update/First/Delete round-trip passed on AutoMigrated table", crudStart)

	// Parity probe: AutoMigrate with autoIncrement + uniqueIndex + time.Time (timestamptz)
	pStart := time.Now()
	if err := db.AutoMigrate(&W64AutoMigAutoID{}); err != nil {
		st := StatusPartiallySupported
		if isUnsupportedSQLState(pgErrCode(err)) {
			st = StatusUnsupported
		}
		recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", st, pgErrCode(err), "1st AutoMigrate: "+pgErrSummary(err), pStart)
		return
	}
	if err := db.AutoMigrate(&W64AutoMigAutoID{}); err != nil {
		recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", StatusPartiallySupported, pgErrCode(err), "2nd AutoMigrate failed: "+pgErrSummary(err), pStart)
		return
	}
	now := time.Now().UTC().Truncate(time.Microsecond)
	row1 := W64AutoMigAutoID{Slug: "mig-slug", Clicks: 1, UpdatedAt: now}
	if err := db.Create(&row1).Error; err != nil || row1.ID <= 0 {
		recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", StatusPartiallySupported, pgErrCode(err), fmt.Sprintf("Create row1 id=%d err=%s", row1.ID, pgErrSummary(err)), pStart)
		return
	}
	row2 := W64AutoMigAutoID{Slug: "mig-slug", Clicks: 2, UpdatedAt: now}
	if err := db.Create(&row2).Error; err == nil {
		recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", StatusPartiallySupported, "", "uniqueIndex created by AutoMigrate did not reject duplicate slug", pStart)
		return
	} else if pgErrCode(err) != "23505" {
		recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", StatusPartiallySupported, pgErrCode(err), "duplicate rejected with non-23505: "+pgErrSummary(err), pStart)
		return
	}
	recordProbe(t, wID, wName, "AutoMigrateAutoIDUniqueIndexTime", StatusImplemented, "", fmt.Sprintf("id=%d idempotent=true dup_23505=true", row1.ID), pStart)
}
