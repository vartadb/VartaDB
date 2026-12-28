//! Wave 64 Addendum-002 (`OD-P3-W64-ADDENDUM-002`): Comprehensive deterministic failpoint and
//! crash-recovery matrix across `ADR-0031` chunked live checkpoints (`VDLC`/`VDLI` v2),
//! `DiskJournal` WAL reclamation, and `ADR-0029` chunked streaming backups (`VDBK` v2).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;
use varta_catalog::CollectionDef;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    encode_frame, encode_frame_with_version, FORMAT_VERSION, FORMAT_VERSION_V2, MAGIC_MANIFEST,
    MAGIC_WAL,
};
use varta_storage::{
    live_ckpt_index_name, peek_live_manifest_version, peek_manifest_version,
    read_backup_manifest_v2, read_chunked_live_checkpoint, read_live_checkpoint_index,
    stream_pitr_wal_restore, write_backup_manifest_v2, write_checkpoint_artifact,
    write_chunked_live_checkpoint, BackupManifestV2, CheckpointCollection, CheckpointState,
    ChunkedBackupReader, ChunkedBackupWriter, DiskConfig, DiskJournal, Failpoint,
    LiveCheckpointIndex, Manifest, StorageOp, WalEntry, BACKUP_FORMAT_CHUNKED_V2,
    MAGIC_LIVE_CKPT_INDEX, MAX_BACKUP_CHUNK_BYTES, MAX_LIVE_CKPT_CHUNK_BYTES,
    MIN_BACKUP_CHUNK_BYTES,
};
use varta_types::ErrorCode;

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("varta_w64_crash_{label}_{}", Uuid::new_v4()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn clone_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let p = entry.path();
        if p.is_file() {
            fs::copy(&p, dst.join(entry.file_name())).unwrap();
        }
    }
}

fn enc_cfg(key: &EncryptionKey, max_frame_bytes: usize) -> DiskConfig {
    DiskConfig {
        encryption_key: Some(key.clone()),
        allow_unencrypted: false,
        max_frame_bytes,
        ..DiskConfig::default()
    }
}

fn sample_state(seq: u64, doc_count: usize, payload_bytes: usize, tag: &str) -> CheckpointState {
    let mut collections = BTreeMap::new();
    let blob = "M".repeat(payload_bytes);
    let mut docs = Vec::with_capacity(doc_count);
    for i in 0..doc_count {
        docs.push(format!(r#"{{"_id":"{tag}_{i:03}","body":"{blob}"}}"#));
    }
    collections.insert(
        "items".to_string(),
        CheckpointCollection {
            def: CollectionDef {
                name: "items".to_string(),
                schema: None,
                indexes: BTreeMap::new(),
            },
            docs_canonical_json: docs,
            version_history: Vec::new(),
        },
    );
    CheckpointState {
        seq,
        collections,
        branches: Vec::new(),
        min_retained_seq: 0,
        rules: Vec::new(),
        sequences: Vec::new(),
        idempotency_markers: vec![(format!("req-{tag}-{seq}"), seq)],
        idempotency_fingerprints: vec![(format!("req-{tag}-{seq}"), format!("sha256-{tag}-{seq}"))],
    }
}

fn wal_marker(seq: u64, req_id: &str, payload_sha: &str) -> WalEntry {
    WalEntry {
        seq,
        txn_id: [u8::try_from(seq & 0xff).unwrap(); 16],
        commit_seq: None,
        ops: vec![StorageOp::IdempotencyMarker {
            request_id: req_id.to_string(),
            commit_seq: seq,
            payload_sha256: Some(payload_sha.to_string()),
        }],
    }
}

fn write_raw_manifest(
    dir: &Path,
    version: u16,
    manifest: &Manifest,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) {
    let payload = serde_json::to_vec(manifest).unwrap();
    let frame = encode_frame_with_version(
        MAGIC_MANIFEST,
        version,
        manifest.checkpoint_seq,
        &payload,
        max_frame_bytes,
        cipher,
    )
    .unwrap();
    fs::write(dir.join("manifest.vdb"), frame).unwrap();
}

fn write_raw_live_index(
    dir: &Path,
    idx: &LiveCheckpointIndex,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) {
    let payload = serde_json::to_vec(idx).unwrap();
    let frame = encode_frame_with_version(
        MAGIC_LIVE_CKPT_INDEX,
        FORMAT_VERSION_V2,
        idx.seq,
        &payload,
        max_frame_bytes,
        cipher,
    )
    .unwrap();
    let name = live_ckpt_index_name(idx.seq, idx.generation);
    fs::write(dir.join(name), frame).unwrap();
}

fn write_backup_fixture(
    dir: &Path,
    seq: u64,
    state: &CheckpointState,
    chunk_size: usize,
    cipher: Option<&AeadCipher>,
) -> BackupManifestV2 {
    fs::create_dir_all(dir).unwrap();
    let mut writer = ChunkedBackupWriter::new(dir, chunk_size, cipher).unwrap();
    serde_json::to_writer(&mut writer, state).unwrap();
    let summary = writer.finish().unwrap();
    let manifest = BackupManifestV2 {
        format_version: BACKUP_FORMAT_CHUNKED_V2,
        encrypted: cipher.is_some(),
        checkpoint_seq: seq,
        chunk_size_bytes: chunk_size,
        total_payload_bytes: summary.total_payload_bytes,
        chunk_chain_sha256: summary.chunk_chain_sha256,
        chunks: summary.chunks,
        wal_archive_file: None,
        has_security_catalog: false,
        wal_archive_first_seq: None,
        wal_archive_last_seq: None,
        checkpoint_generation: None,
        checkpoint_commit_seq: None,
    };
    write_backup_manifest_v2(dir, &manifest, cipher).unwrap();
    manifest
}

fn flip_byte(path: &Path, offset: usize, mask: u8) {
    let mut bytes = fs::read(path).unwrap();
    bytes[offset] ^= mask;
    fs::write(path, bytes).unwrap();
}

fn set_payload_len_header(path: &Path, bogus_len: u32) {
    let mut bytes = fs::read(path).unwrap();
    bytes[16..20].copy_from_slice(&bogus_len.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

fn truncate_file_half(path: &Path) {
    let len = fs::metadata(path).unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(len / 2)
        .unwrap();
}

fn read_backup_bytes(
    dir: &Path,
    manifest: &BackupManifestV2,
    cipher: Option<&AeadCipher>,
) -> Result<Vec<u8>, varta_types::VartaError> {
    let mut reader = ChunkedBackupReader::new(dir, manifest, cipher)?;
    let mut out = Vec::new();
    reader
        .read_to_end(&mut out)
        .map_err(|e| varta_types::VartaError::corruption(e.to_string()))?;
    reader.verify_complete()?;
    Ok(out)
}

#[test]
fn crash_matrix_partial_ckpt_publication_and_orphan_recovery() {
    let root = temp_dir("partial_orphan");
    let dir = root.join("live");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);

    let s1 = sample_state(10, 6, 4096, "g1");
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        j.checkpoint_chunked(&s1, 4096).unwrap();
        j.append_commit(&wal_marker(11, "tail-11", "sha-11"))
            .unwrap();
        j.append_commit(&wal_marker(12, "tail-12", "sha-12"))
            .unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Simulate a crashed gen=2 publication BEFORE manifest.vdb or index publication:
        // valid c0, truncated c1, missing c2, plus orphan temp artifacts and stale reclaim temp.
        let stage = root.join("stage_g2");
        fs::create_dir_all(&stage).unwrap();
        let s2 = sample_state(12, 8, 4096, "g2");
        let (_, idx2) =
            write_chunked_live_checkpoint(&stage, cfg.max_frame_bytes, Some(&cipher), &s2, 2, 4096)
                .unwrap();
        assert!(idx2.chunks.len() >= 3);
        fs::copy(
            stage.join(&idx2.chunks[0].file_name),
            dir.join(&idx2.chunks[0].file_name),
        )
        .unwrap();
        fs::copy(
            stage.join(&idx2.chunks[1].file_name),
            dir.join(&idx2.chunks[1].file_name),
        )
        .unwrap();
        truncate_file_half(&dir.join(&idx2.chunks[1].file_name));
        fs::write(dir.join("ckpt_12_g2_c000002.vdb.tmp"), b"PARTIAL_CHUNK").unwrap();
        fs::write(dir.join("ckpt_12_g2.idx.vdb.tmp"), b"PARTIAL_IDX").unwrap();
        fs::write(dir.join("ckpt_50_g1_c000000.vdb.tmp"), b"OLD_TMP").unwrap();
        fs::write(dir.join("manifest.tmp"), b"PARTIAL_MANIFEST").unwrap();
        fs::write(dir.join("wal.log.reclaim.tmp"), b"PARTIAL_RECLAIM").unwrap();
        // Legacy v1 file without `_g` token must not break reopen or be misclassified as older gen.
        fs::write(dir.join("ckpt_5.vdb"), b"LEGACY_FILE").unwrap();
    }

    // Reopen MUST ignore aborted gen=2 files and all `.tmp` orphans, recovering gen=1 + [11, 12].
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 10);
        assert_eq!(rec.latest_seq, 12);
        let seqs: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![11, 12]);
        assert_eq!(
            rec.checkpoint.unwrap().idempotency_markers,
            s1.idempotency_markers
        );

        // Publish gen=2 then gen=3 and verify orphan `.tmp` + gen<3 artifacts are pruned.
        let s2 = sample_state(12, 8, 4096, "g2");
        j.checkpoint_chunked(&s2, 4096).unwrap();
        j.append_commit(&wal_marker(13, "tail-13", "sha-13"))
            .unwrap();
        let s3 = sample_state(13, 8, 4096, "g3");
        j.checkpoint_chunked(&s3, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 3);

        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(!names
            .iter()
            .any(|n| n.starts_with("ckpt_") && n.ends_with(".tmp")));
        assert!(!names.iter().any(|n| n.contains("_g1")));
        assert!(!names.iter().any(|n| n.contains("_g2")));
        assert!(names.iter().any(|n| n == "ckpt_13_g3.idx.vdb"));
        assert!(names.iter().any(|n| n == "ckpt_5.vdb"));
    }

    // Reopen gen=3 cleanly.
    {
        let (_j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 13);
        assert!(rec.replayed_wal_entries.is_empty());
    }

    // Partial VDBK backup (missing manifest + orphan chunk tmp) fails closed.
    let partial_bak = root.join("bak_partial");
    fs::create_dir_all(&partial_bak).unwrap();
    fs::write(partial_bak.join("backup_chunk_000000.vdb"), b"PARTIAL").unwrap();
    fs::write(partial_bak.join("backup_chunk_000001.tmp"), b"PARTIAL_TMP").unwrap();
    assert!(peek_manifest_version(&partial_bak.join("manifest.vdb")).is_err());
    assert!(read_backup_manifest_v2(&partial_bak, Some(&cipher)).is_err());

    // Valid VDBK backup with benign orphan `.tmp` files still reads cleanly.
    let valid_bak = root.join("bak_with_tmp");
    let bak_m = write_backup_fixture(&valid_bak, 10, &s1, 4096, Some(&cipher));
    fs::write(valid_bak.join("backup_chunk_000000.tmp"), b"ORPHAN_TMP").unwrap();
    fs::write(valid_bak.join("manifest.tmp"), b"ORPHAN_M_TMP").unwrap();
    let decoded = read_backup_bytes(&valid_bak, &bak_m, Some(&cipher)).unwrap();
    let decoded_state: CheckpointState = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(decoded_state, s1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_missing_duplicated_reordered_and_crafted_chunks_vdlc_and_vdbk() {
    let root = temp_dir("chunk_order");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);
    let state = sample_state(12, 8, 4096, "ord");

    // Build live VDLC/VDLI fixture with >= 4 chunks.
    let live_dir = root.join("live");
    let (idx_name, idx) = {
        let (mut j, _) = DiskJournal::open(&live_dir, &cfg).unwrap();
        j.checkpoint_chunked(&state, 4096).unwrap();
        let name = j.manifest().checkpoint_file.clone().unwrap();
        let parsed =
            read_live_checkpoint_index(&live_dir, &name, 12, 1, cfg.max_frame_bytes, Some(&cipher))
                .unwrap();
        assert!(
            parsed.chunks.len() >= 4,
            "got {} chunks",
            parsed.chunks.len()
        );
        (name, parsed)
    };
    let last_idx = idx.chunks.len() - 1;
    let first_chunk = &idx.chunks[0].file_name;
    let mid_chunk = &idx.chunks[1].file_name;
    let last_chunk = &idx.chunks[last_idx].file_name;

    // 1. Missing first, middle, last chunk.
    for (label, fname) in [
        ("vdlc_miss_first", first_chunk),
        ("vdlc_miss_mid", mid_chunk),
        ("vdlc_miss_last", last_chunk),
    ] {
        let d = root.join(label);
        clone_dir(&live_dir, &d);
        fs::remove_file(d.join(fname)).unwrap();
        assert!(DiskJournal::open(&d, &cfg).is_err(), "{label}");
    }

    // 2. Truncated last chunk, missing index, truncated index.
    let d_trunc_last = root.join("vdlc_trunc_last");
    clone_dir(&live_dir, &d_trunc_last);
    truncate_file_half(&d_trunc_last.join(last_chunk));
    assert!(DiskJournal::open(&d_trunc_last, &cfg).is_err());

    let d_miss_idx = root.join("vdlc_miss_idx");
    clone_dir(&live_dir, &d_miss_idx);
    fs::remove_file(d_miss_idx.join(&idx_name)).unwrap();
    assert!(DiskJournal::open(&d_miss_idx, &cfg).is_err());

    let d_trunc_idx = root.join("vdlc_trunc_idx");
    clone_dir(&live_dir, &d_trunc_idx);
    truncate_file_half(&d_trunc_idx.join(&idx_name));
    assert!(DiskJournal::open(&d_trunc_idx, &cfg).is_err());

    // 3. Swapped 0<->1 and duplicated 0->1 chunks.
    let d_swap = root.join("vdlc_swap");
    clone_dir(&live_dir, &d_swap);
    fs::copy(live_dir.join(mid_chunk), d_swap.join(first_chunk)).unwrap();
    fs::copy(live_dir.join(first_chunk), d_swap.join(mid_chunk)).unwrap();
    assert!(DiskJournal::open(&d_swap, &cfg).is_err());

    let d_dup = root.join("vdlc_dup");
    clone_dir(&live_dir, &d_dup);
    fs::copy(live_dir.join(first_chunk), d_dup.join(mid_chunk)).unwrap();
    assert!(DiskJournal::open(&d_dup, &cfg).is_err());

    // 4. Crafted VDLI index mutations (reordered, duplicated, gap, traversal filename, bad total, bad chain, bad seq/gen).
    let mut bad_indices = Vec::new();

    let mut reordered = idx.clone();
    reordered.chunks.swap(0, 1);
    bad_indices.push(("idx_reorder", reordered));

    let mut duped = idx.clone();
    duped.chunks[1] = duped.chunks[0].clone();
    bad_indices.push(("idx_dup", duped));

    let mut gap = idx.clone();
    gap.chunks[1].index = 2;
    bad_indices.push(("idx_gap", gap));

    let mut traversal = idx.clone();
    traversal.chunks[0].file_name = "../evil.vdb".to_string();
    bad_indices.push(("idx_traversal", traversal));

    let mut bad_total = idx.clone();
    bad_total.total_plain_bytes = bad_total.total_plain_bytes.saturating_add(1);
    bad_indices.push(("idx_total", bad_total));

    let mut bad_chain = idx.clone();
    bad_chain.chunk_chain_sha256 = "00".repeat(32);
    bad_indices.push(("idx_chain", bad_chain));

    for (label, crafted) in bad_indices {
        let d = root.join(label);
        clone_dir(&live_dir, &d);
        write_raw_live_index(&d, &crafted, cfg.max_frame_bytes, Some(&cipher));
        assert!(DiskJournal::open(&d, &cfg).is_err(), "{label}");
    }

    assert!(read_chunked_live_checkpoint(
        &live_dir,
        &idx_name,
        13,
        1,
        cfg.max_frame_bytes,
        Some(&cipher)
    )
    .is_err());
    assert!(read_chunked_live_checkpoint(
        &live_dir,
        &idx_name,
        12,
        2,
        cfg.max_frame_bytes,
        Some(&cipher)
    )
    .is_err());

    // Build encrypted VDBK backup fixture with >= 4 chunks.
    let bak_dir = root.join("bak");
    let bak_m = write_backup_fixture(&bak_dir, 12, &state, 4096, Some(&cipher));
    assert!(bak_m.chunks.len() >= 4);
    let b_first = &bak_m.chunks[0].file_name;
    let b_mid = &bak_m.chunks[1].file_name;
    let b_last = &bak_m.chunks[bak_m.chunks.len() - 1].file_name;

    for (label, fname) in [("vdbk_miss_first", b_first), ("vdbk_miss_last", b_last)] {
        let d = root.join(label);
        clone_dir(&bak_dir, &d);
        fs::remove_file(d.join(fname)).unwrap();
        assert!(
            read_backup_bytes(&d, &bak_m, Some(&cipher)).is_err(),
            "{label}"
        );
    }

    let d_b_trunc_last = root.join("vdbk_trunc_last");
    clone_dir(&bak_dir, &d_b_trunc_last);
    truncate_file_half(&d_b_trunc_last.join(b_last));
    assert!(read_backup_bytes(&d_b_trunc_last, &bak_m, Some(&cipher)).is_err());

    let d_b_swap = root.join("vdbk_swap");
    clone_dir(&bak_dir, &d_b_swap);
    fs::copy(bak_dir.join(b_mid), d_b_swap.join(b_first)).unwrap();
    fs::copy(bak_dir.join(b_first), d_b_swap.join(b_mid)).unwrap();
    assert!(read_backup_bytes(&d_b_swap, &bak_m, Some(&cipher)).is_err());

    let d_b_dup = root.join("vdbk_dup");
    clone_dir(&bak_dir, &d_b_dup);
    fs::copy(bak_dir.join(b_first), d_b_dup.join(b_mid)).unwrap();
    assert!(read_backup_bytes(&d_b_dup, &bak_m, Some(&cipher)).is_err());

    let d_b_extra = root.join("vdbk_extra");
    clone_dir(&bak_dir, &d_b_extra);
    fs::write(d_b_extra.join("backup_chunk_999999.vdb"), b"EXTRA").unwrap();
    assert!(read_backup_bytes(&d_b_extra, &bak_m, Some(&cipher)).is_err());

    // Crafted BackupManifestV2 mutations (reordered, duplicated, gap, traversal name, bad total, bad chain).
    let mut b_reorder = bak_m.clone();
    b_reorder.chunks.swap(0, 1);
    assert!(read_backup_bytes(&bak_dir, &b_reorder, Some(&cipher)).is_err());

    let mut b_dup = bak_m.clone();
    b_dup.chunks[1] = b_dup.chunks[0].clone();
    assert!(read_backup_bytes(&bak_dir, &b_dup, Some(&cipher)).is_err());

    let mut b_gap = bak_m.clone();
    b_gap.chunks[1].index = 2;
    assert!(read_backup_bytes(&bak_dir, &b_gap, Some(&cipher)).is_err());

    let mut b_traversal = bak_m.clone();
    b_traversal.chunks[0].file_name = "../evil.vdb".to_string();
    assert!(read_backup_bytes(&bak_dir, &b_traversal, Some(&cipher)).is_err());

    let mut b_total = bak_m.clone();
    b_total.total_payload_bytes = b_total.total_payload_bytes.saturating_add(1);
    assert!(read_backup_bytes(&bak_dir, &b_total, Some(&cipher)).is_err());

    let mut b_chain = bak_m.clone();
    b_chain.chunk_chain_sha256 = "ff".repeat(32);
    assert!(read_backup_bytes(&bak_dir, &b_chain, Some(&cipher)).is_err());

    // Empty ChunkedBackupWriter and invalid chunk sizes rejected.
    let empty_dir = root.join("empty_bak");
    fs::create_dir_all(&empty_dir).unwrap();
    assert!(ChunkedBackupWriter::new(&empty_dir, 4096, Some(&cipher))
        .unwrap()
        .finish()
        .is_err());
    assert_eq!(
        ChunkedBackupWriter::new(&empty_dir, MIN_BACKUP_CHUNK_BYTES - 1, Some(&cipher))
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    assert_eq!(
        ChunkedBackupWriter::new(&empty_dir, MAX_BACKUP_CHUNK_BYTES + 1, Some(&cipher))
            .unwrap_err()
            .code,
        ErrorCode::InvalidQuery
    );
    assert_eq!(
        write_chunked_live_checkpoint(
            &empty_dir,
            cfg.max_frame_bytes,
            Some(&cipher),
            &state,
            1,
            MAX_LIVE_CKPT_CHUNK_BYTES + 1
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidQuery
    );

    // Unencrypted VDBK backup positive + non-canonical filename rejection.
    let plain_bak = root.join("plain_bak");
    let plain_m = write_backup_fixture(&plain_bak, 12, &state, 4096, None);
    let plain_bytes = read_backup_bytes(&plain_bak, &plain_m, None).unwrap();
    let plain_state: CheckpointState = serde_json::from_slice(&plain_bytes).unwrap();
    assert_eq!(plain_state, state);
    let mut plain_bad_name = plain_m;
    plain_bad_name.chunks[0].file_name = "../escape.vdb".to_string();
    assert!(read_backup_bytes(&plain_bak, &plain_bad_name, None).is_err());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_manifest_failpoints_and_monotonic_generations() {
    let root = temp_dir("failpoints");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);

    let s1 = sample_state(10, 4, 2048, "s1");
    let s2 = sample_state(11, 4, 2048, "s2");
    let s3 = sample_state(12, 4, 2048, "s3");

    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        j.checkpoint_chunked(&s1, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 1);

        // Pre-populate partial manifest.tmp and fail BeforeManifestReplace for gen=2.
        fs::write(dir.join("manifest.tmp"), b"STALE_PARTIAL_MANIFEST").unwrap();
        let (idx2, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s2, 2, 4096)
                .unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(11, 2, idx2.clone())
            .is_err());
        j.set_failpoint(Failpoint::None);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert_eq!(j.manifest().checkpoint_seq, 10);

        // Reject generation 0 and generation <= current.
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(11, 0, idx2.clone())
            .is_err());
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(11, 1, idx2)
            .is_err());
    }

    // Reopen must recover gen=1, then commit gen=2, then abort gen=3.
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 10);
        assert_eq!(j.manifest().checkpoint_generation, 1);

        j.checkpoint_chunked(&s2, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 2);
        assert_eq!(j.next_checkpoint_generation(), 3);

        let (idx3, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s3, 3, 4096)
                .unwrap();
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(12, 2, idx3.clone())
            .is_err());
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(12, 3, idx3)
            .is_err());
        j.set_failpoint(Failpoint::None);
    }

    // Reopen recovers gen=2, commits gen=3, then exercises WAL failpoints.
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 11);
        assert_eq!(j.manifest().checkpoint_generation, 2);

        j.checkpoint_chunked(&s3, 4096).unwrap();
        assert_eq!(j.manifest().checkpoint_generation, 3);
        assert_eq!(j.last_seq(), 12);

        j.set_failpoint(Failpoint::BeforeWalWrite);
        assert!(j.append_commit(&wal_marker(13, "r13", "h13")).is_err());
        assert_eq!(j.last_seq(), 12);

        j.set_failpoint(Failpoint::DiskFullOnWal);
        assert!(j.append_commit(&wal_marker(13, "r13", "h13")).is_err());
        assert_eq!(j.last_seq(), 12);

        j.set_failpoint(Failpoint::None);
        j.append_commit(&wal_marker(13, "r13", "h13")).unwrap();
        assert_eq!(j.last_seq(), 13);

        j.set_failpoint(Failpoint::AfterWalWriteBeforeSync);
        let err = j.append_commit(&wal_marker(14, "r14", "h14")).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownCommit);
        j.set_failpoint(Failpoint::None);
    }

    // Reopen after AfterWalWriteBeforeSync recovers both seq 13 and intact seq 14 frame.
    {
        let (_j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 12);
        let seqs: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![13, 14]);
    }

    // Legacy v1 publish_checkpoint_and_reclaim_wal BeforeManifestReplace leaves prior v1 intact.
    let leg_dir = root.join("legacy_fp");
    fs::create_dir_all(&leg_dir).unwrap();
    {
        let (mut j, _) = DiskJournal::open(&leg_dir, &cfg).unwrap();
        let ls1 = sample_state(4, 2, 1024, "l1");
        let n1 =
            write_checkpoint_artifact(&leg_dir, cfg.max_frame_bytes, Some(&cipher), &ls1).unwrap();
        j.publish_checkpoint_and_reclaim_wal(4, n1).unwrap();
        assert_eq!(j.manifest().checkpoint_seq, 4);

        let ls2 = sample_state(5, 2, 1024, "l2");
        let n2 =
            write_checkpoint_artifact(&leg_dir, cfg.max_frame_bytes, Some(&cipher), &ls2).unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j.publish_checkpoint_and_reclaim_wal(5, n2).is_err());
        j.set_failpoint(Failpoint::None);
    }
    {
        let (j, rec) = DiskJournal::open(&leg_dir, &cfg).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        assert_eq!(rec.checkpoint_seq, 4);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_wal_reclamation_interruption_and_replay_bounds() {
    let root = temp_dir("wal_reclaim");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);

    let s10 = sample_state(10, 4, 2048, "w10");
    let s12 = sample_state(12, 4, 2048, "w12");
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        j.checkpoint_chunked(&s10, 4096).unwrap();
        for seq in 11..=14 {
            j.append_commit(&wal_marker(
                seq,
                &format!("wal-req-{seq}"),
                &format!("sha-{seq}"),
            ))
            .unwrap();
        }
        // Simulate crash strictly AFTER manifest.vdb v2 updated for seq=12 (gen=2),
        // leaving unreclaimed wal.log (containing 11..=14) and partial wal.log.reclaim.tmp!
        let (idx2, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s12, 2, 4096)
                .unwrap();
        let m2 = Manifest {
            format_version: FORMAT_VERSION_V2,
            encrypted: true,
            checkpoint_seq: 12,
            checkpoint_file: Some(idx2),
            wal_file: "wal.log".to_string(),
            checkpoint_generation: 2,
            checkpoint_chunked: true,
            security_catalog_version: None,
            security_catalog_generation: None,
        };
        write_raw_manifest(
            &dir,
            FORMAT_VERSION_V2,
            &m2,
            cfg.max_frame_bytes,
            Some(&cipher),
        );
        fs::write(dir.join("wal.log.reclaim.tmp"), b"HALF_WRITTEN_RECLAIM").unwrap();
    }

    // Clone tests for torn tail, gap, duplicate, and pre-ckpt corruption.
    let d_torn = root.join("reclaim_torn");
    clone_dir(&dir, &d_torn);
    let orig_wal_len = fs::metadata(d_torn.join("wal.log")).unwrap().len();
    let frame15 = encode_frame(
        MAGIC_WAL,
        15,
        &serde_json::to_vec(&wal_marker(15, "wal-req-15", "sha-15")).unwrap(),
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap();
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(d_torn.join("wal.log"))
            .unwrap();
        f.write_all(&frame15[..frame15.len() / 2]).unwrap();
    }
    {
        let (_j, rec) = DiskJournal::open(&d_torn, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 12);
        let seqs: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![13, 14]);
        assert_eq!(
            fs::metadata(d_torn.join("wal.log")).unwrap().len(),
            orig_wal_len
        );
    }

    let d_gap = root.join("reclaim_gap");
    clone_dir(&dir, &d_gap);
    let frame16 = encode_frame(
        MAGIC_WAL,
        16,
        &serde_json::to_vec(&wal_marker(16, "wal-req-16", "sha-16")).unwrap(),
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap();
    OpenOptions::new()
        .append(true)
        .open(d_gap.join("wal.log"))
        .unwrap()
        .write_all(&frame16)
        .unwrap();
    assert_eq!(
        DiskJournal::open(&d_gap, &cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    let d_dup = root.join("reclaim_dup");
    clone_dir(&dir, &d_dup);
    let frame13_dup = encode_frame(
        MAGIC_WAL,
        13,
        &serde_json::to_vec(&wal_marker(13, "wal-req-13", "sha-13")).unwrap(),
        cfg.max_frame_bytes,
        Some(&cipher),
    )
    .unwrap();
    OpenOptions::new()
        .append(true)
        .open(d_dup.join("wal.log"))
        .unwrap()
        .write_all(&frame13_dup)
        .unwrap();
    assert_eq!(
        DiskJournal::open(&d_dup, &cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    // Mid-file corruption even inside an already-checkpointed entry (seq=11) fails closed.
    let d_corrupt_pre = root.join("reclaim_corrupt_pre");
    clone_dir(&dir, &d_corrupt_pre);
    flip_byte(&d_corrupt_pre.join("wal.log"), 52, 0xaa);
    assert_eq!(
        DiskJournal::open(&d_corrupt_pre, &cfg).unwrap_err().code,
        ErrorCode::Corruption
    );

    // Reopen healthy unreclaimed DB: skips [11, 12], replays strictly [13, 14], then reclaims cleanly.
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 12);
        assert_eq!(rec.latest_seq, 14);
        let seqs: Vec<u64> = rec.replayed_wal_entries.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![13, 14]);
        let s14 = sample_state(14, 4, 2048, "w14");
        j.checkpoint_chunked(&s14, 4096).unwrap();
        assert_eq!(fs::metadata(dir.join("wal.log")).unwrap().len(), 0);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_v1_v2_upgrade_with_wal_tail_and_version_compat() {
    let root = temp_dir("v1_v2_compat");
    let dir = root.join("db");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);

    let s5 = sample_state(5, 4, 1024, "v1");
    let s7 = sample_state(7, 6, 2048, "v2");
    {
        let (mut j, _) = DiskJournal::open(&dir, &cfg).unwrap();
        let ckpt5 =
            write_checkpoint_artifact(&dir, cfg.max_frame_bytes, Some(&cipher), &s5).unwrap();
        j.publish_checkpoint_and_reclaim_wal(5, ckpt5).unwrap();
        for seq in 6..=8 {
            j.append_commit(&wal_marker(
                seq,
                &format!("upgrade-req-{seq}"),
                &format!("sha-{seq}"),
            ))
            .unwrap();
        }
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
    }

    // Abort v1->v2 upgrade with BeforeManifestReplace: must keep v1 + tail [6, 7, 8] intact.
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION);
        assert_eq!(rec.checkpoint_seq, 5);
        assert_eq!(
            rec.replayed_wal_entries
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![6, 7, 8]
        );
        let (idx7, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s7, 1, 4096)
                .unwrap();
        j.set_failpoint(Failpoint::BeforeManifestReplace);
        assert!(j
            .publish_chunked_checkpoint_and_reclaim_wal(7, 1, idx7)
            .is_err());
        j.set_failpoint(Failpoint::None);
    }

    // Reopen must still be v1 with tail [6, 7, 8], then upgrade cleanly to v2 at seq=7 preserving seq=8!
    {
        let (mut j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(
            peek_live_manifest_version(&dir.join("manifest.vdb")).unwrap(),
            1
        );
        assert_eq!(rec.checkpoint_seq, 5);
        assert_eq!(
            rec.replayed_wal_entries
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![6, 7, 8]
        );
        let (idx7, _) =
            write_chunked_live_checkpoint(&dir, cfg.max_frame_bytes, Some(&cipher), &s7, 1, 4096)
                .unwrap();
        j.publish_chunked_checkpoint_and_reclaim_wal(7, 1, idx7)
            .unwrap();
    }

    // Reopen v2 and verify seq=8 WAL tail survived upgrade!
    {
        let (j, rec) = DiskJournal::open(&dir, &cfg).unwrap();
        assert_eq!(j.manifest().format_version, FORMAT_VERSION_V2);
        assert_eq!(j.manifest().checkpoint_generation, 1);
        assert!(j.manifest().checkpoint_chunked);
        assert_eq!(rec.checkpoint_seq, 7);
        assert_eq!(rec.latest_seq, 8);
        assert_eq!(
            rec.replayed_wal_entries
                .iter()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![8]
        );
    }

    // Unsupported manifest version (99) fails closed.
    let d_v99 = root.join("v99");
    clone_dir(&dir, &d_v99);
    let m99 = Manifest {
        format_version: 99,
        encrypted: true,
        checkpoint_seq: 7,
        checkpoint_file: None,
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 1,
        checkpoint_chunked: true,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    write_raw_manifest(&d_v99, 99, &m99, cfg.max_frame_bytes, Some(&cipher));
    assert_eq!(
        DiskJournal::open(&d_v99, &cfg).unwrap_err().code,
        ErrorCode::UnsupportedVersion
    );

    // v2 manifest with checkpoint_chunked=false fails closed.
    let d_bad_flag = root.join("v2_not_chunked");
    clone_dir(&dir, &d_bad_flag);
    let m_bad = Manifest {
        format_version: FORMAT_VERSION_V2,
        encrypted: true,
        checkpoint_seq: 7,
        checkpoint_file: Some("ckpt_7_g1.idx.vdb".to_string()),
        wal_file: "wal.log".to_string(),
        checkpoint_generation: 1,
        checkpoint_chunked: false,
        security_catalog_version: None,
        security_catalog_generation: None,
    };
    write_raw_manifest(
        &d_bad_flag,
        FORMAT_VERSION_V2,
        &m_bad,
        cfg.max_frame_bytes,
        Some(&cipher),
    );
    assert!(DiskJournal::open(&d_bad_flag, &cfg).is_err());

    // Encryption flag mismatch rejected on BOTH live VDLI/VDLC and VDBK.
    let plain_cfg = DiskConfig {
        encryption_key: None,
        allow_unencrypted: true,
        ..DiskConfig::default()
    };
    assert!(DiskJournal::open(&dir, &plain_cfg).is_err());

    let plain_dir = root.join("plain_live");
    {
        let (mut j, _) = DiskJournal::open(&plain_dir, &plain_cfg).unwrap();
        j.checkpoint_chunked(&s7, 4096).unwrap();
    }
    assert!(DiskJournal::open(&plain_dir, &cfg).is_err());

    let bak_enc = root.join("bak_enc");
    let _ = write_backup_fixture(&bak_enc, 7, &s7, 4096, Some(&cipher));
    assert!(read_backup_manifest_v2(&bak_enc, None).is_err());

    let bak_plain = root.join("bak_plain");
    let _ = write_backup_fixture(&bak_plain, 7, &s7, 4096, None);
    assert!(read_backup_manifest_v2(&bak_plain, Some(&cipher)).is_err());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_wrong_key_header_and_interior_corruption_vdlc_vdbk_and_wal_archive() {
    let root = temp_dir("header_corrupt");
    let key = EncryptionKey::generate();
    let wrong_key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);
    let wrong_cipher = AeadCipher::new(&wrong_key);
    let cfg = enc_cfg(&key, DiskConfig::default().max_frame_bytes);
    let state = sample_state(12, 8, 4096, "hdr");

    // Live VDLC/VDLI fixture.
    let live_dir = root.join("live");
    let (idx_name, idx) = {
        let (mut j, _) = DiskJournal::open(&live_dir, &cfg).unwrap();
        j.checkpoint_chunked(&state, 4096).unwrap();
        let name = j.manifest().checkpoint_file.clone().unwrap();
        let parsed =
            read_live_checkpoint_index(&live_dir, &name, 12, 1, cfg.max_frame_bytes, Some(&cipher))
                .unwrap();
        (name, parsed)
    };
    let c0_name = &idx.chunks[0].file_name;

    // Header + interior + tag mutations on VDLC chunk 0.
    for (label, offset, mask) in [
        ("vdlc_magic", 0usize, 0xffu8),
        ("vdlc_version", 4, 0x01),
        ("vdlc_flags", 6, 0x01),
        ("vdlc_seq", 8, 0x01),
    ] {
        let d = root.join(label);
        clone_dir(&live_dir, &d);
        flip_byte(&d.join(c0_name), offset, mask);
        assert!(DiskJournal::open(&d, &cfg).is_err(), "{label}");
    }
    let d_vdlc_len = root.join("vdlc_len");
    clone_dir(&live_dir, &d_vdlc_len);
    set_payload_len_header(&d_vdlc_len.join(c0_name), u32::MAX);
    assert!(DiskJournal::open(&d_vdlc_len, &cfg).is_err());

    let d_vdlc_mid = root.join("vdlc_mid");
    clone_dir(&live_dir, &d_vdlc_mid);
    let c0_len = fs::metadata(d_vdlc_mid.join(c0_name)).unwrap().len() as usize;
    flip_byte(&d_vdlc_mid.join(c0_name), c0_len / 2, 0x5a);
    assert!(DiskJournal::open(&d_vdlc_mid, &cfg).is_err());

    let d_vdlc_tag = root.join("vdlc_tag");
    clone_dir(&live_dir, &d_vdlc_tag);
    flip_byte(&d_vdlc_tag.join(c0_name), c0_len - 1, 0x01);
    assert!(DiskJournal::open(&d_vdlc_tag, &cfg).is_err());

    // Header + interior + tag + wrong-key mutations on VDLI index.
    for (label, offset, mask) in [("vdli_magic", 0usize, 0xffu8), ("vdli_version", 4, 0x01)] {
        let d = root.join(label);
        clone_dir(&live_dir, &d);
        flip_byte(&d.join(&idx_name), offset, mask);
        assert!(DiskJournal::open(&d, &cfg).is_err(), "{label}");
    }
    let d_vdli_mid = root.join("vdli_mid");
    clone_dir(&live_dir, &d_vdli_mid);
    let idx_len = fs::metadata(d_vdli_mid.join(&idx_name)).unwrap().len() as usize;
    flip_byte(&d_vdli_mid.join(&idx_name), idx_len / 2, 0x3c);
    assert!(DiskJournal::open(&d_vdli_mid, &cfg).is_err());

    let d_vdli_tag = root.join("vdli_tag");
    clone_dir(&live_dir, &d_vdli_tag);
    flip_byte(&d_vdli_tag.join(&idx_name), idx_len - 1, 0x01);
    assert!(DiskJournal::open(&d_vdli_tag, &cfg).is_err());

    assert!(read_live_checkpoint_index(
        &live_dir,
        &idx_name,
        12,
        1,
        cfg.max_frame_bytes,
        Some(&wrong_cipher)
    )
    .is_err());

    // Backup VDBK fixture.
    let bak_dir = root.join("bak");
    let bak_m = write_backup_fixture(&bak_dir, 12, &state, 4096, Some(&cipher));
    let bc0 = &bak_m.chunks[0].file_name;

    for (label, offset, mask) in [
        ("vdbk_magic", 0usize, 0xffu8),
        ("vdbk_version", 4, 0x01),
        ("vdbk_flags", 6, 0x01),
        ("vdbk_seq", 8, 0x01),
    ] {
        let d = root.join(label);
        clone_dir(&bak_dir, &d);
        flip_byte(&d.join(bc0), offset, mask);
        assert!(
            read_backup_bytes(&d, &bak_m, Some(&cipher)).is_err(),
            "{label}"
        );
    }
    let d_b_len = root.join("vdbk_len");
    clone_dir(&bak_dir, &d_b_len);
    set_payload_len_header(&d_b_len.join(bc0), u32::MAX);
    assert!(read_backup_bytes(&d_b_len, &bak_m, Some(&cipher)).is_err());

    let d_b_mid = root.join("vdbk_mid");
    clone_dir(&bak_dir, &d_b_mid);
    let bc0_len = fs::metadata(d_b_mid.join(bc0)).unwrap().len() as usize;
    flip_byte(&d_b_mid.join(bc0), bc0_len / 2, 0x77);
    assert!(read_backup_bytes(&d_b_mid, &bak_m, Some(&cipher)).is_err());

    let d_b_tag = root.join("vdbk_tag");
    clone_dir(&bak_dir, &d_b_tag);
    flip_byte(&d_b_tag.join(bc0), bc0_len - 1, 0x01);
    assert!(read_backup_bytes(&d_b_tag, &bak_m, Some(&cipher)).is_err());

    assert!(read_backup_bytes(&bak_dir, &bak_m, Some(&wrong_cipher)).is_err());

    // Backup manifest.vdb header, interior, tag, wrong-key mutations.
    for (label, offset, mask) in [("bm_magic", 0usize, 0xffu8), ("bm_version", 4, 0x01)] {
        let d = root.join(label);
        clone_dir(&bak_dir, &d);
        flip_byte(&d.join("manifest.vdb"), offset, mask);
        assert!(
            read_backup_manifest_v2(&d, Some(&cipher)).is_err(),
            "{label}"
        );
    }
    let d_bm_mid = root.join("bm_mid");
    clone_dir(&bak_dir, &d_bm_mid);
    let bm_len = fs::metadata(d_bm_mid.join("manifest.vdb")).unwrap().len() as usize;
    flip_byte(&d_bm_mid.join("manifest.vdb"), bm_len / 2, 0x22);
    assert!(read_backup_manifest_v2(&d_bm_mid, Some(&cipher)).is_err());

    let d_bm_tag = root.join("bm_tag");
    clone_dir(&bak_dir, &d_bm_tag);
    flip_byte(&d_bm_tag.join("manifest.vdb"), bm_len - 1, 0x01);
    assert!(read_backup_manifest_v2(&d_bm_tag, Some(&cipher)).is_err());

    assert!(read_backup_manifest_v2(&bak_dir, Some(&wrong_cipher)).is_err());

    // Corrupted WAL archive fails stream_pitr_wal_restore fail-closed.
    let wal_arch = root.join("wal_archive.log");
    let mut wal_bytes = Vec::new();
    for seq in 1..=3 {
        wal_bytes.extend_from_slice(
            &encode_frame(
                MAGIC_WAL,
                seq,
                &serde_json::to_vec(&wal_marker(seq, &format!("pitr-{seq}"), "sha")).unwrap(),
                cfg.max_frame_bytes,
                Some(&cipher),
            )
            .unwrap(),
        );
    }
    fs::write(&wal_arch, wal_bytes).unwrap();
    let wal_len = fs::metadata(&wal_arch).unwrap().len() as usize;
    flip_byte(&wal_arch, wal_len / 2, 0x99);
    let dst_wal = root.join("restored_wal.log");
    assert!(stream_pitr_wal_restore(
        &wal_arch,
        &dst_wal,
        3,
        Some(&cipher),
        Some(&cipher),
        cfg.max_frame_bytes
    )
    .is_err());
    assert!(!dst_wal.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn crash_matrix_bounded_chunk_size_and_no_single_frame_artifact() {
    let root = temp_dir("bounded");
    let live_dir = root.join("live");
    let bak_dir = root.join("bak");
    let key = EncryptionKey::generate();
    let cipher = AeadCipher::new(&key);

    // ~320 KiB serialized JSON written under a strict 32 KiB max_frame_bytes ceiling
    // (10x smaller than the full payload — proves zero full-payload single-frame artifact!).
    let small_cap = 32 * 1024;
    let cfg = enc_cfg(&key, small_cap);
    let state = sample_state(20, 32, 10 * 1024, "bound");
    let full_json = serde_json::to_vec(&state).unwrap();
    assert!(full_json.len() > 256 * 1024);
    assert!(full_json.len() > small_cap * 8);

    // Live VDLC/VDLI bounded chunks.
    let (idx_name, idx) = {
        let (mut j, _) = DiskJournal::open(&live_dir, &cfg).unwrap();
        j.checkpoint_chunked(&state, 4096).unwrap();
        let name = j.manifest().checkpoint_file.clone().unwrap();
        let parsed =
            read_live_checkpoint_index(&live_dir, &name, 20, 1, small_cap, Some(&cipher)).unwrap();
        (name, parsed)
    };
    assert!(idx.chunks.len() >= 64, "got {} chunks", idx.chunks.len());
    assert_eq!(
        idx.total_plain_bytes,
        idx.chunks.iter().map(|c| c.plain_len).sum::<u64>()
    );
    assert!(!live_dir.join("ckpt_20.vdb").exists());
    assert!(fs::metadata(live_dir.join(&idx_name)).unwrap().len() <= small_cap as u64);
    for meta in &idx.chunks {
        let len = fs::metadata(live_dir.join(&meta.file_name)).unwrap().len();
        assert!(
            len <= 4096 + 256 && len <= small_cap as u64,
            "live chunk '{}' ({len} B) exceeded bound",
            meta.file_name
        );
    }

    // Reopen under the exact same 32 KiB max_frame_bytes ceiling!
    {
        let (_j, rec) = DiskJournal::open(&live_dir, &cfg).unwrap();
        assert_eq!(rec.checkpoint_seq, 20);
        assert_eq!(rec.checkpoint.unwrap(), state);
    }

    // VDBK bounded chunks.
    let bak_m = write_backup_fixture(&bak_dir, 20, &state, 4096, Some(&cipher));
    assert!(
        bak_m.chunks.len() >= 64,
        "got {} chunks",
        bak_m.chunks.len()
    );
    assert!(!bak_dir.join("backup.vdb").exists());
    for meta in &bak_m.chunks {
        let len = fs::metadata(bak_dir.join(&meta.file_name)).unwrap().len();
        assert!(
            len <= 4096 + 128,
            "backup chunk '{}' ({len} B) exceeded bound",
            meta.file_name
        );
    }
    let roundtrip = read_backup_bytes(&bak_dir, &bak_m, Some(&cipher)).unwrap();
    assert_eq!(roundtrip, full_json);

    let _ = fs::remove_dir_all(&root);
}
