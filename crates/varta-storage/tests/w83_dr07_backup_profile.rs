//! Isolated DR-07 Opsi 3 profiling benchmark (NO production code changes).
//! Measures exact per-stage breakdown of the RC12 ADR-0040 live-checkpoint backup path
//! on a ~96 MiB encrypted VDLI v2 checkpoint matching wave63's 1M-doc JSON shape.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::{BufReader, Cursor, Read, Write};
use std::time::Instant;

use uuid::Uuid;
use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::{
    read_chunked_live_checkpoint_stream, validate_checkpoint_json_meta_streaming,
    write_chunked_live_checkpoint_with, ChunkedBackupWriter, DEFAULT_BACKUP_CHUNK_BYTES,
    DEFAULT_LIVE_CKPT_CHUNK_BYTES,
};

fn build_wave63_like_json(docs: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(docs * 102);
    out.extend_from_slice(
        br#"{"seq":1850,"checkpoint_commit_seq":1849,"collections":{"items":{"def":{"name":"items","schema":null,"indexes":{}},"version_history":["#,
    );
    for i in 0..docs {
        if i > 0 {
            out.push(b',');
        }
        let s = format!(
            r#"{{"id":"d{i:07}","seq":{},"doc_canonical_json":"{{\"_id\":\"d{i:07}\",\"amount\":{},\"bucket\":{}}}"}}"#,
            (i / 500) + 1,
            i % 1000,
            i % 100
        );
        out.extend_from_slice(s.as_bytes());
    }
    out.extend_from_slice(br#"]}},"branches":[],"min_retained_seq":1849}"#);
    out
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
fn w83_dr07_profile_live_ckpt_backup_stages() {
    let docs = 930_000usize; // ~95-96 MiB matching wave63 RC12 legs (94.6-96.1 MB)
    let json = build_wave63_like_json(docs);
    let total_bytes = json.len();
    let mib = total_bytes as f64 / (1024.0 * 1024.0);
    println!("FIXTURE docs={docs} bytes={total_bytes} mib={mib:.2}");

    let root = std::env::temp_dir().join(format!("varta_w83_prof_{}", Uuid::new_v4()));
    let src_dir = root.join("src");
    fs::create_dir_all(&src_dir).unwrap();

    let src_key = EncryptionKey::generate();
    let bak_key = EncryptionKey::generate();
    let src_cipher = AeadCipher::new(&src_key);
    let bak_cipher = AeadCipher::new(&bak_key);
    let max_frame = 16 * 1024 * 1024;
    let seq = 1850u64;
    let gen = 1u64;

    let t_setup = Instant::now();
    let (idx_name, _idx) = write_chunked_live_checkpoint_with(
        &src_dir,
        seq,
        max_frame,
        Some(&src_cipher),
        gen,
        DEFAULT_LIVE_CKPT_CHUNK_BYTES,
        |w| {
            w.write_all(&json).unwrap();
            Ok(())
        },
    )
    .unwrap();
    println!(
        "SETUP write_encrypted_live_ckpt_s={:.3}",
        t_setup.elapsed().as_secs_f64()
    );

    // Stage A: read + AEAD decrypt + SHA-256 chain check only (-> io::sink())
    let mut a_times = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let n = read_chunked_live_checkpoint_stream(
            &src_dir,
            &idx_name,
            seq,
            gen,
            max_frame,
            Some(&src_cipher),
            |r| Ok(std::io::copy(r, &mut std::io::sink()).unwrap()),
        )
        .unwrap();
        assert_eq!(n as usize, total_bytes);
        a_times.push(t.elapsed().as_secs_f64());
    }

    // Stage B: read + decrypt + re-encrypt + chunk write + fsync (NO JSON validation)
    let mut b_times = Vec::new();
    for i in 0..3 {
        let dest = root.join(format!("bak_b_{i}"));
        fs::create_dir_all(&dest).unwrap();
        let t = Instant::now();
        let mut cw =
            ChunkedBackupWriter::new(&dest, DEFAULT_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        read_chunked_live_checkpoint_stream(
            &src_dir,
            &idx_name,
            seq,
            gen,
            max_frame,
            Some(&src_cipher),
            |r| {
                std::io::copy(r, &mut cw).unwrap();
                Ok(())
            },
        )
        .unwrap();
        let _ = cw.finish().unwrap();
        b_times.push(t.elapsed().as_secs_f64());
        let _ = fs::remove_dir_all(&dest);
    }

    // Stage C: EXACT RC12 backup path (read + decrypt + TeeReader + BufReader(64K) + validate_checkpoint_json_meta_streaming + re-encrypt + write + fsync)
    let mut c_times = Vec::new();
    for i in 0..3 {
        let dest = root.join(format!("bak_c_{i}"));
        fs::create_dir_all(&dest).unwrap();
        let t = Instant::now();
        let mut cw =
            ChunkedBackupWriter::new(&dest, DEFAULT_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        let cs = read_chunked_live_checkpoint_stream(
            &src_dir,
            &idx_name,
            seq,
            gen,
            max_frame,
            Some(&src_cipher),
            |reader| {
                struct TeeReader<'a, R, W> {
                    reader: R,
                    writer: &'a mut W,
                }
                impl<R: Read, W: Write> Read for TeeReader<'_, R, W> {
                    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                        let n = self.reader.read(buf)?;
                        if n > 0 {
                            self.writer.write_all(&buf[..n])?;
                        }
                        Ok(n)
                    }
                }
                let tee = TeeReader {
                    reader,
                    writer: &mut cw,
                };
                let mut br = BufReader::with_capacity(64 * 1024, tee);
                let cs_opt = validate_checkpoint_json_meta_streaming(&mut br, seq)?;
                let _ = std::io::copy(&mut br, &mut std::io::sink()).unwrap();
                Ok(cs_opt)
            },
        )
        .unwrap();
        assert_eq!(cs, Some(1849));
        let _ = cw.finish().unwrap();
        c_times.push(t.elapsed().as_secs_f64());
        let _ = fs::remove_dir_all(&dest);
    }

    // Stage D: Pure CPU validate_checkpoint_json_meta_streaming from in-memory Cursor<&[u8]>
    let mut d_times = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let cs = validate_checkpoint_json_meta_streaming(Cursor::new(&json[..]), seq).unwrap();
        assert_eq!(cs, Some(1849));
        d_times.push(t.elapsed().as_secs_f64());
    }

    // Stage E: Pure CPU validate_checkpoint_json_meta_streaming via BufReader(64K) over in-memory slice (matches TeeReader path)
    let mut e_times = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let mut br = BufReader::with_capacity(64 * 1024, Cursor::new(&json[..]));
        let cs = validate_checkpoint_json_meta_streaming(&mut br, seq).unwrap();
        assert_eq!(cs, Some(1849));
        e_times.push(t.elapsed().as_secs_f64());
    }

    // Stage F: unencrypted live checkpoint read + SHA-256 chain check only (separates disk+SHA256 from ChaCha20-Poly1305 AEAD decrypt)
    let plain_dir = root.join("src_plain");
    fs::create_dir_all(&plain_dir).unwrap();
    let (plain_idx, _) = write_chunked_live_checkpoint_with(
        &plain_dir,
        seq,
        max_frame,
        None,
        gen,
        DEFAULT_LIVE_CKPT_CHUNK_BYTES,
        |w| {
            w.write_all(&json).unwrap();
            Ok(())
        },
    )
    .unwrap();
    let mut f_times = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let n = read_chunked_live_checkpoint_stream(
            &plain_dir,
            &plain_idx,
            seq,
            gen,
            max_frame,
            None,
            |r| Ok(std::io::copy(r, &mut std::io::sink()).unwrap()),
        )
        .unwrap();
        assert_eq!(n as usize, total_bytes);
        f_times.push(t.elapsed().as_secs_f64());
    }

    // Stage G: unencrypted ChunkedBackupWriter (separates disk write+fsync from ChaCha20-Poly1305 AEAD encrypt)
    let mut g_times = Vec::new();
    for i in 0..3 {
        let dest = root.join(format!("bak_g_{i}"));
        fs::create_dir_all(&dest).unwrap();
        let t = Instant::now();
        let mut cw = ChunkedBackupWriter::new(&dest, DEFAULT_BACKUP_CHUNK_BYTES, None).unwrap();
        cw.write_all(&json).unwrap();
        let _ = cw.finish().unwrap();
        g_times.push(t.elapsed().as_secs_f64());
        let _ = fs::remove_dir_all(&dest);
    }

    // Stage H: encrypted ChunkedBackupWriter only (memory -> AEAD encrypt + write + fsync; approximates RC10 write path!)
    let mut h_times = Vec::new();
    for i in 0..3 {
        let dest = root.join(format!("bak_h_{i}"));
        fs::create_dir_all(&dest).unwrap();
        let t = Instant::now();
        let mut cw =
            ChunkedBackupWriter::new(&dest, DEFAULT_BACKUP_CHUNK_BYTES, Some(&bak_cipher)).unwrap();
        cw.write_all(&json).unwrap();
        let _ = cw.finish().unwrap();
        h_times.push(t.elapsed().as_secs_f64());
        let _ = fs::remove_dir_all(&dest);
    }

    let ma = median(a_times.clone());
    let mb = median(b_times.clone());
    let mc = median(c_times.clone());
    let md = median(d_times.clone());
    let me = median(e_times.clone());
    let mf = median(f_times.clone());
    let mg = median(g_times.clone());
    let mh = median(h_times.clone());

    println!(
        "STAGE_A_READ_DECRYPT_SHA256    runs={a_times:.3?} med_s={ma:.3} mib_s={:.2}",
        mib / ma
    );
    println!(
        "STAGE_B_A_PLUS_REENC_WRITE     runs={b_times:.3?} med_s={mb:.3} mib_s={:.2}",
        mib / mb
    );
    println!(
        "STAGE_C_EXACT_RC12_PATH        runs={c_times:.3?} med_s={mc:.3} mib_s={:.2}",
        mib / mc
    );
    println!(
        "STAGE_D_JSON_META_SLICE_CPU    runs={d_times:.3?} med_s={md:.3} mib_s={:.2}",
        mib / md
    );
    println!(
        "STAGE_E_JSON_META_READER_CPU   runs={e_times:.3?} med_s={me:.3} mib_s={:.2}",
        mib / me
    );
    println!(
        "STAGE_F_PLAIN_READ_SHA256      runs={f_times:.3?} med_s={mf:.3} mib_s={:.2}",
        mib / mf
    );
    println!(
        "STAGE_G_PLAIN_BACKUP_WRITE     runs={g_times:.3?} med_s={mg:.3} mib_s={:.2}",
        mib / mg
    );
    println!(
        "STAGE_H_ENC_BACKUP_WRITE_ONLY  runs={h_times:.3?} med_s={mh:.3} mib_s={:.2}",
        mib / mh
    );
    println!(
        "EST_AEAD_DECRYPT_ONLY_S={:.3} ({:.1}% of Stage C)",
        ma - mf,
        (ma - mf) / mc * 100.0
    );
    println!(
        "EST_AEAD_ENCRYPT_ONLY_S={:.3} ({:.1}% of Stage C)",
        mh - mg,
        (mh - mg) / mc * 100.0
    );
    println!(
        "DELTA_C_MINUS_B_S={:.3} ({:.1}% of total Stage C)",
        mc - mb,
        (mc - mb) / mc * 100.0
    );

    let _ = fs::remove_dir_all(&root);
}
