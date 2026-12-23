//! P2 Scale & Soak Benchmark (`S08` / `M13-03`):
//! 1. Verifies `VDBS` v2 segment point lookups over a dataset >= 4x `HybridBlockCache` RAM budget.
//! 2. Measures concurrent 16-writer `GroupCommitter` WAL throughput & p50/p95/p99/p99.9 latency.
//! 3. Runs a configurable mixed read/write soak loop tracking RSS, CPU, disk I/O, errors,
//!    per-window degradation, and post-soak WAL durability recovery.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::{
    CheckpointState, DiskConfig, DiskJournal, GroupCommitConfig, GroupCommitter, HybridBlockCache,
    HybridCacheConfig, SegmentReader, SegmentRecord, SegmentWriteOptions, SegmentWriter, StorageOp,
};

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn percentile_us(samples: &mut [u128], pct: f64) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let idx = ((samples.len() as f64) * pct).floor() as usize;
    samples[idx.min(samples.len() - 1)]
}

fn sample_rss_and_cpu() -> (u64, String) {
    let pid = std::process::id().to_string();
    let out = Command::new("ps")
        .args(["-o", "rss=,time=,%cpu=", "-p", &pid])
        .output();
    let Ok(out) = out else {
        return (0, "unknown".to_string());
    };
    if !out.status.success() {
        return (0, "unknown".to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let rss = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let cpu_time = parts.next().unwrap_or("?");
    let cpu_pct = parts.next().unwrap_or("?");
    (rss, format!("time={cpu_time},cpu={cpu_pct}%"))
}

fn main() {
    let dir = std::env::temp_dir().join(format!("varta_p2_bench_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let _dir_guard = TempDirGuard(dir.clone());
    let seg_path = dir.join("scale_4x.vdb");
    let key = EncryptionKey::generate();

    let num_docs: usize = std::env::var("VARTA_BENCH_DOCS")
        .ok()
        .and_then(|v| v.replace('_', "").parse().ok())
        .unwrap_or(4_000);
    let soak_secs: u64 = std::env::var("VARTA_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let wal_rotate_bytes: u64 = std::env::var("VARTA_SOAK_WAL_ROTATE_BYTES")
        .ok()
        .and_then(|v| v.replace('_', "").parse().ok())
        .unwrap_or(16 * 1024 * 1024);
    let cache_budget = if num_docs >= 100_000 {
        64 * 1024 * 1024usize // 64 MiB cache for 1M docs (~1 GiB segment -> ~15x cache RAM)
    } else {
        512 * 1024usize
    };

    let (mut peak_rss_kib, _) = sample_rss_and_cpu();

    // 1. Write VDBS v2 segment with num_docs (~1 KiB each).
    let write_start = Instant::now();
    let payload = "x".repeat(900);
    let mut opts = SegmentWriteOptions::new(1, 1);
    opts.block_target_bytes = 16 * 1024;

    let mut writer =
        SegmentWriter::create(&seg_path, opts, num_docs, Some(AeadCipher::new(&key))).unwrap();
    for i in 0..num_docs {
        let id = format!("doc_{i:07}");
        writer
            .push(SegmentRecord {
                collection: "scale".to_string(),
                id: id.clone(),
                commit_seq: 1,
                doc_canonical_json: Some(format!(r#"{{"_id":"{id}","pad":"{payload}"}}"#)),
            })
            .unwrap();
    }
    let footer = writer.finish().unwrap();
    let write_elapsed = write_start.elapsed().as_secs_f64();
    let file_bytes = fs::metadata(&seg_path).unwrap().len();
    assert_eq!(footer.entry_count as usize, num_docs);
    assert!(
        file_bytes >= 4 * (cache_budget as u64),
        "dataset ({file_bytes} B) must be >= 4x cache ({} B)",
        4 * cache_budget
    );
    let (rss_after_write, cpu_after_write) = sample_rss_and_cpu();
    peak_rss_kib = peak_rss_kib.max(rss_after_write);
    println!(
        "Segment written: docs={} | file_size={} KiB | cache_budget={} KiB | ratio={:.1}x | write_rate={:.0} docs/s | rss={} KiB | {cpu_after_write}",
        footer.entry_count,
        file_bytes / 1024,
        cache_budget / 1024,
        (file_bytes as f64) / (cache_budget as f64),
        (num_docs as f64) / write_elapsed,
        rss_after_write,
    );

    let reader =
        SegmentReader::open(&seg_path, 16 * 1024 * 1024, Some(AeadCipher::new(&key))).unwrap();
    let cache = HybridBlockCache::new(HybridCacheConfig {
        max_cache_bytes: cache_budget,
    });

    let lookups = 10_000usize.min(num_docs);
    let mut latencies = Vec::with_capacity(lookups);
    let mut lookup_errors = 0u64;
    let t0 = Instant::now();
    for i in 0..lookups {
        let target = format!("doc_{:07}", (i * 73) % num_docs);
        let start = Instant::now();
        match reader.get_visible("scale", &target, 1, Some(&cache)) {
            Ok(Some(_)) => {}
            _ => lookup_errors += 1,
        }
        latencies.push(start.elapsed().as_micros());
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let stats = cache.stats();
    let (rss_after_lookup, cpu_after_lookup) = sample_rss_and_cpu();
    peak_rss_kib = peak_rss_kib.max(rss_after_lookup);
    assert!(stats.current_bytes <= stats.max_bytes);
    println!(
        "4x+ HybridCache Point Lookups ({lookups} ops): {:.0} ops/s | p50={} us | p95={} us | p99={} us | p99.9={} us | errors={lookup_errors} | cache_bytes={} / {} | evictions={} | hits={} | misses={} | rss={} KiB | {cpu_after_lookup}",
        (lookups as f64) / elapsed,
        percentile_us(&mut latencies, 0.50),
        percentile_us(&mut latencies, 0.95),
        percentile_us(&mut latencies, 0.99),
        percentile_us(&mut latencies, 0.999),
        stats.current_bytes,
        stats.max_bytes,
        stats.evictions,
        stats.hits,
        stats.misses,
        rss_after_lookup,
    );

    // 2. Concurrent GroupCommitter benchmark (16 writers x 25 commits = 400 durable commits).
    let disk_cfg = DiskConfig {
        encryption_key: Some(key.clone()),
        ..DiskConfig::default()
    };
    // Initialize manifest & WAL cleanly under exclusive directory lock, then release before GroupCommitter.
    {
        let (journal, _) = DiskJournal::open(&dir, &disk_cfg).unwrap();
        drop(journal);
    }

    let wal_path = dir.join("wal.log");
    let mut gc = Some(Arc::new(
        GroupCommitter::open(
            &wal_path,
            0,
            16 * 1024 * 1024,
            Some(AeadCipher::new(&key)),
            GroupCommitConfig::default(),
        )
        .unwrap(),
    ));
    let gc_start = Instant::now();
    let mut handles = Vec::new();
    for t in 0..16u8 {
        let gc_ref = Arc::clone(gc.as_ref().unwrap());
        handles.push(thread::spawn(move || {
            let mut lats = Vec::with_capacity(25);
            let mut errs = 0u64;
            for i in 0..25u8 {
                let s = Instant::now();
                if gc_ref
                    .append_and_sync(
                        [t; 16],
                        vec![StorageOp::DeleteRecord {
                            collection: "scale".to_string(),
                            id: format!("k_{t}_{i}"),
                        }],
                    )
                    .is_err()
                {
                    errs += 1;
                }
                lats.push(s.elapsed().as_micros());
            }
            (lats, errs)
        }));
    }
    let mut gc_lats = Vec::new();
    let mut gc_errors = 0u64;
    for h in handles {
        let (lats, errs) = h.join().unwrap();
        gc_lats.extend(lats);
        gc_errors += errs;
    }
    let gc_elapsed = gc_start.elapsed().as_secs_f64();
    let gc_stats = gc.as_ref().unwrap().stats();
    let mut total_committed_seq = gc_stats.total_commits;
    let mut commits_since_checkpoint = gc_stats.total_commits;
    let mut last_checkpoint_seq = 0u64;
    let mut checkpoint_count = 0u64;
    assert_eq!(gc_stats.last_seq, total_committed_seq);

    let gc_ops = (gc_stats.total_commits as f64) / gc_elapsed;
    let gc_p50 = percentile_us(&mut gc_lats, 0.50);
    let gc_p95 = percentile_us(&mut gc_lats, 0.95);
    let gc_p99 = percentile_us(&mut gc_lats, 0.99);
    let gc_p999 = percentile_us(&mut gc_lats, 0.999);
    let wal_bytes_after_gc = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    println!(
        "GroupCommit (16 writers, {} commits): {:.0} ops/s | p50={} us | p95={} us | p99={} us ({:.2} ms) | p99.9={} us | errors={gc_errors} | total_fsyncs={} | wal_bytes={wal_bytes_after_gc}",
        gc_stats.total_commits,
        gc_ops,
        gc_p50,
        gc_p95,
        gc_p99,
        (gc_p99 as f64) / 1000.0,
        gc_p999,
        gc_stats.total_fsyncs,
    );

    // 3. Mixed read/write soak loop with bounded WAL checkpoint rotation & 60s degradation monitoring.
    let mut soak_ops = 0u64;
    let mut soak_errors = 0u64;
    if soak_secs > 0 {
        let soak_start = Instant::now();
        let soak_deadline = soak_start + Duration::from_secs(soak_secs);
        let mut window_start = Instant::now();
        let mut window_lats = Vec::new();
        let mut window_idx = 1u64;

        while Instant::now() < soak_deadline {
            let op_start = Instant::now();
            let target = format!("doc_{:07}", (soak_ops as usize * 31) % num_docs);
            if reader
                .get_visible("scale", &target, 1, Some(&cache))
                .ok()
                .flatten()
                .is_none()
            {
                soak_errors += 1;
            }
            match gc.as_ref().unwrap().append_and_sync(
                [0xAA; 16],
                vec![StorageOp::DeleteRecord {
                    collection: "scale".to_string(),
                    id: format!("soak_{soak_ops}"),
                }],
            ) {
                Ok(_seq) => {
                    total_committed_seq += 1;
                    commits_since_checkpoint += 1;
                }
                Err(e) => {
                    soak_errors += 1;
                    if soak_errors == 1 {
                        eprintln!("First soak write error at op={soak_ops}: {e}");
                    }
                }
            }
            window_lats.push(op_start.elapsed().as_micros());
            soak_ops += 1;

            let wal_bytes_now = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
            if wal_bytes_now >= wal_rotate_bytes {
                drop(gc.take());
                let (mut journal, recovered_mid) = DiskJournal::open(&dir, &disk_cfg).unwrap();
                assert_eq!(
                    recovered_mid.replayed_wal_entries.len(),
                    commits_since_checkpoint as usize,
                    "mid-soak WAL replay count mismatch before checkpoint #{checkpoint_count}"
                );
                assert_eq!(recovered_mid.latest_seq, total_committed_seq);
                journal
                    .checkpoint(&CheckpointState {
                        seq: total_committed_seq,
                        collections: BTreeMap::new(),
                        branches: Vec::new(),
                        min_retained_seq: 0,
                        rules: Vec::new(),
                        sequences: Vec::new(),
                        idempotency_markers: Vec::new(),
                        idempotency_fingerprints: Vec::new(),
                    })
                    .unwrap();
                drop(journal);
                last_checkpoint_seq = total_committed_seq;
                commits_since_checkpoint = 0;
                checkpoint_count += 1;
                gc = Some(Arc::new(
                    GroupCommitter::open(
                        &wal_path,
                        last_checkpoint_seq,
                        16 * 1024 * 1024,
                        Some(AeadCipher::new(&key)),
                        GroupCommitConfig::default(),
                    )
                    .unwrap(),
                ));
            }

            if window_start.elapsed() >= Duration::from_secs(60) || Instant::now() >= soak_deadline
            {
                let w_elapsed = window_start.elapsed().as_secs_f64().max(0.001);
                let w_ops = window_lats.len() as f64 / w_elapsed;
                let (rss_now, cpu_now) = sample_rss_and_cpu();
                peak_rss_kib = peak_rss_kib.max(rss_now);
                let wal_bytes = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
                println!(
                    "Soak window #{window_idx} ({:.0}s): {:.1} ops/s | p50={} us | p95={} us | p99={} us | p99.9={} us | errors={soak_errors} | wal_bytes={wal_bytes} | checkpoints={checkpoint_count} | rss={rss_now} KiB | {cpu_now}",
                    soak_start.elapsed().as_secs_f64(),
                    w_ops,
                    percentile_us(&mut window_lats, 0.50),
                    percentile_us(&mut window_lats, 0.95),
                    percentile_us(&mut window_lats, 0.99),
                    percentile_us(&mut window_lats, 0.999),
                );
                window_lats.clear();
                window_start = Instant::now();
                window_idx += 1;
            }
        }
    }

    // 4. Durability verification: drop GroupCommitter and reopen checkpoint + WAL via DiskJournal.
    drop(gc.take());
    let (_journal, recovered) = DiskJournal::open(&dir, &disk_cfg).unwrap();
    let wal_replayed = recovered.replayed_wal_entries.len();
    let total_errors = lookup_errors + gc_errors + soak_errors;
    println!(
        "Durability recovery check: checkpoint_seq={} | latest_seq={} | expected_total_commits={total_committed_seq} | expected_tail_wal={commits_since_checkpoint} | replayed_wal_entries={wal_replayed} | checkpoints={checkpoint_count} | peak_rss={peak_rss_kib} KiB | total_errors={total_errors}",
        recovered.checkpoint_seq,
        recovered.latest_seq,
    );
    assert_eq!(recovered.checkpoint_seq, last_checkpoint_seq);
    assert_eq!(wal_replayed, commits_since_checkpoint as usize);
    assert_eq!(recovered.latest_seq, total_committed_seq);
    assert_eq!(
        total_errors, 0,
        "benchmark completed with unexpected errors"
    );
}
