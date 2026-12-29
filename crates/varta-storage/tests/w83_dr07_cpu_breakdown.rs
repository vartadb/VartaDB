//! Pure CPU breakdown of sha256_hex vs crc32_ieee vs ChaCha20-Poly1305 on 91.53 MiB (23x 4 MiB chunks).
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Instant;
use varta_security::{sha256_hex, AeadCipher, EncryptionKey};
use varta_storage::format::crc32_ieee;
use varta_storage::DEFAULT_BACKUP_CHUNK_BYTES;

fn med(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
fn w83_dr07_cpu_breakdown_sha256_crc_aead() {
    let total = 95_971_375usize;
    let buf = vec![0x5au8; total];
    let mib = total as f64 / (1024.0 * 1024.0);
    let chunk = DEFAULT_BACKUP_CHUNK_BYTES;
    let cipher = AeadCipher::new(&EncryptionKey::generate());

    let mut sha_t = Vec::new();
    let mut crc_t = Vec::new();
    let mut enc_t = Vec::new();
    let mut dec_t = Vec::new();

    for _ in 0..3 {
        let t = Instant::now();
        let mut acc = 0usize;
        for c in buf.chunks(chunk) {
            acc ^= sha256_hex(c).len();
        }
        assert!(acc > 0);
        sha_t.push(t.elapsed().as_secs_f64());

        let t = Instant::now();
        let mut cr = 0u32;
        for c in buf.chunks(chunk) {
            cr ^= crc32_ieee(c);
        }
        assert!(cr != 0 || cr == 0);
        crc_t.push(t.elapsed().as_secs_f64());

        let t = Instant::now();
        let mut cts = Vec::new();
        for (i, c) in buf.chunks(chunk).enumerate() {
            cts.push(cipher.seal(c, &(i as u64).to_le_bytes()).unwrap());
        }
        enc_t.push(t.elapsed().as_secs_f64());

        let t = Instant::now();
        let mut dec_bytes = 0usize;
        for (i, (nonce, ct)) in cts.iter().enumerate() {
            dec_bytes += cipher
                .open(nonce, ct, &(i as u64).to_le_bytes())
                .unwrap()
                .len();
        }
        assert_eq!(dec_bytes, total);
        dec_t.push(t.elapsed().as_secs_f64());
    }

    let ms = med(sha_t.clone());
    let mc = med(crc_t.clone());
    let me = med(enc_t.clone());
    let md = med(dec_t.clone());
    println!(
        "CPU_SHA256_HEX_SCALAR  runs={sha_t:.3?} med_s={ms:.3} mib_s={:.2}",
        mib / ms
    );
    println!(
        "CPU_CRC32_IEEE         runs={crc_t:.3?} med_s={mc:.3} mib_s={:.2}",
        mib / mc
    );
    println!(
        "CPU_CHACHA20_ENCRYPT   runs={enc_t:.3?} med_s={me:.3} mib_s={:.2}",
        mib / me
    );
    println!(
        "CPU_CHACHA20_DECRYPT   runs={dec_t:.3?} med_s={md:.3} mib_s={:.2}",
        mib / md
    );
}
