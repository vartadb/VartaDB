//! Versioned, endian-explicit binary framing for Manifest, WAL, and Checkpoint files.

use std::io::{self, Read};

use varta_security::{AeadCipher, NONCE_LEN};
use varta_types::{Result, VartaError};

/// Format version for P1 on-disk artifacts.
pub const FORMAT_VERSION: u16 = 1;
/// Format version for P2 on-disk segments and v2 manifests.
pub const FORMAT_VERSION_V2: u16 = 2;
/// Magic bytes for WAL segments.
pub const MAGIC_WAL: [u8; 4] = *b"VDBW";
/// Magic bytes for Checkpoint files.
pub const MAGIC_CHECKPOINT: [u8; 4] = *b"VDBC";
/// Magic bytes for Manifest files.
pub const MAGIC_MANIFEST: [u8; 4] = *b"VDBM";
/// Magic bytes for P2 immutable disk segments.
pub const MAGIC_SEGMENT: [u8; 4] = *b"VDBS";

const FLAG_ENCRYPTED: u8 = 0x01;
const HEADER_LEN: usize = 48;

/// Result of reading a single frame from a stream.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameRead {
    /// Successfully decoded and authenticated/checksummed frame.
    Ok { seq: u64, payload: Vec<u8> },
    /// Clean end-of-stream before any header bytes.
    Eof,
    /// Incomplete trailing write at the end of the file (candidate for truncation).
    TornTrailingWrite,
}

/// Compile-time slicing-by-8 IEEE CRC-32 lookup tables (`0xedb8_8320`, `#![forbid(unsafe_code)]`).
const CRC32_SLICE8: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xedb8_8320 & mask);
            bit += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
};

/// Incrementally updates a running IEEE CRC-32 state (initialized with `0xffff_ffff`)
/// without requiring contiguous caller buffers, using safe slicing-by-8 tables.
pub fn crc32_ieee_update(mut crc: u32, mut data: &[u8]) -> u32 {
    while data.len() >= 8 {
        let lo = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) ^ crc;
        let hi = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        crc = CRC32_SLICE8[7][(lo & 0xff) as usize]
            ^ CRC32_SLICE8[6][((lo >> 8) & 0xff) as usize]
            ^ CRC32_SLICE8[5][((lo >> 16) & 0xff) as usize]
            ^ CRC32_SLICE8[4][((lo >> 24) & 0xff) as usize]
            ^ CRC32_SLICE8[3][(hi & 0xff) as usize]
            ^ CRC32_SLICE8[2][((hi >> 8) & 0xff) as usize]
            ^ CRC32_SLICE8[1][((hi >> 16) & 0xff) as usize]
            ^ CRC32_SLICE8[0][((hi >> 24) & 0xff) as usize];
        data = &data[8..];
    }
    for &byte in data {
        crc = (crc >> 8) ^ CRC32_SLICE8[0][((crc ^ u32::from(byte)) & 0xff) as usize];
    }
    crc
}

/// Computes standard IEEE CRC-32 checksum without external dependencies.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    !crc32_ieee_update(0xffff_ffffu32, data)
}

/// Encodes a versioned, checksummed (and optionally AEAD-encrypted) binary frame (v1).
pub fn encode_frame(
    magic: [u8; 4],
    seq: u64,
    plaintext: &[u8],
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<Vec<u8>> {
    encode_frame_with_version(
        magic,
        FORMAT_VERSION,
        seq,
        plaintext,
        max_frame_bytes,
        cipher,
    )
}

/// Encodes a binary frame with an explicit format version (`1` or `2`).
pub fn encode_frame_with_version(
    magic: [u8; 4],
    version: u16,
    seq: u64,
    plaintext: &[u8],
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<Vec<u8>> {
    if plaintext.len() > max_frame_bytes {
        return Err(VartaError::resource_limit(format!(
            "frame plaintext {} bytes exceeds max_frame_bytes ({max_frame_bytes})",
            plaintext.len()
        )));
    }

    let owned_ct: Vec<u8>;
    let (flags, nonce, payload): (u8, [u8; NONCE_LEN], &[u8]) = match cipher {
        Some(c) => {
            // Ciphertext length is plaintext.len() + 16-byte Poly1305 tag.
            let ct_len = plaintext.len().saturating_add(16);
            let ct_len_u32 = u32::try_from(ct_len).map_err(|_| {
                VartaError::resource_limit("encrypted frame payload exceeds u32::MAX")
            })?;
            let aad = build_aad(magic, version, FLAG_ENCRYPTED, seq, ct_len_u32);
            let (nonce, ct) = c.seal(plaintext, &aad)?;
            owned_ct = ct;
            (FLAG_ENCRYPTED, nonce, owned_ct.as_slice())
        }
        None => (0u8, [0u8; NONCE_LEN], plaintext),
    };

    let payload_len = u32::try_from(payload.len())
        .map_err(|_| VartaError::resource_limit("frame payload exceeds u32::MAX"))?;

    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&magic);
    out.extend_from_slice(&version.to_le_bytes());
    out.push(flags);
    out.push(0); // reserved
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&nonce);

    // Compute streaming CRC32 over header prefix (0..20), nonce (20..44), and payload
    // without allocating a duplicate full-frame scratch buffer.
    let crc = {
        let state = crc32_ieee_update(0xffff_ffffu32, &out[0..44]);
        !crc32_ieee_update(state, payload)
    };
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decodes and verifies a single v1 frame from `reader`.
pub fn decode_frame<R: Read>(
    reader: &mut R,
    expected_magic: [u8; 4],
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<FrameRead> {
    decode_frame_with_version(
        reader,
        expected_magic,
        FORMAT_VERSION,
        max_frame_bytes,
        cipher,
    )
}

/// Decodes and verifies a single frame with an expected format version from `reader`.
pub fn decode_frame_with_version<R: Read>(
    reader: &mut R,
    expected_magic: [u8; 4],
    expected_version: u16,
    max_frame_bytes: usize,
    cipher: Option<&AeadCipher>,
) -> Result<FrameRead> {
    let mut header = [0u8; HEADER_LEN];
    let first_read = read_exact_or_torn(reader, &mut header)?;
    match first_read {
        ExactRead::Eof => return Ok(FrameRead::Eof),
        ExactRead::Torn => return Ok(FrameRead::TornTrailingWrite),
        ExactRead::Full => {}
    }

    if header[0..4] != expected_magic {
        return Err(VartaError::corruption("invalid frame magic bytes"));
    }

    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != expected_version {
        return Err(VartaError::unsupported(format!(
            "unsupported on-disk format version {version}"
        )));
    }

    let flags = header[6];
    let is_encrypted = (flags & FLAG_ENCRYPTED) != 0;
    if is_encrypted != cipher.is_some() {
        return Err(VartaError::corruption(
            "encryption mode mismatch between file and engine configuration",
        ));
    }

    let seq = u64::from_le_bytes([
        header[8], header[9], header[10], header[11], header[12], header[13], header[14],
        header[15],
    ]);
    let payload_len = u32::from_le_bytes([header[16], header[17], header[18], header[19]]) as usize;

    // Length-prefix bound checked BEFORE allocation.
    let max_allowed = max_frame_bytes.saturating_add(64);
    if payload_len > max_allowed {
        return Err(VartaError::corruption(format!(
            "frame payload length {payload_len} exceeds bound {max_allowed}"
        )));
    }

    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&header[20..44]);
    let expected_crc = u32::from_le_bytes([header[44], header[45], header[46], header[47]]);

    let mut payload = vec![0u8; payload_len];
    match read_exact_or_torn(reader, &mut payload)? {
        ExactRead::Eof | ExactRead::Torn => return Ok(FrameRead::TornTrailingWrite),
        ExactRead::Full => {}
    }

    // Verify CRC32 integrity first using streaming updates (zero extra frame-sized allocation).
    let actual_crc = {
        let state = crc32_ieee_update(0xffff_ffffu32, &header[0..20]);
        let state = crc32_ieee_update(state, &nonce);
        !crc32_ieee_update(state, &payload)
    };
    if actual_crc != expected_crc {
        return Err(VartaError::corruption(
            "frame CRC32 integrity verification failed",
        ));
    }

    let plaintext = match cipher {
        Some(c) => {
            let aad = build_aad(
                expected_magic,
                version,
                flags,
                seq,
                u32::try_from(payload_len).unwrap_or(u32::MAX),
            );
            c.open(&nonce, &payload, &aad)?
        }
        None => payload,
    };

    Ok(FrameRead::Ok {
        seq,
        payload: plaintext,
    })
}

fn build_aad(magic: [u8; 4], version: u16, flags: u8, seq: u64, payload_len: u32) -> [u8; 20] {
    let mut aad = [0u8; 20];
    aad[0..4].copy_from_slice(&magic);
    aad[4..6].copy_from_slice(&version.to_le_bytes());
    aad[6] = flags;
    aad[7] = 0;
    aad[8..16].copy_from_slice(&seq.to_le_bytes());
    aad[16..20].copy_from_slice(&payload_len.to_le_bytes());
    aad
}

enum ExactRead {
    Full,
    Eof,
    Torn,
}

fn read_exact_or_torn<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<ExactRead> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(ExactRead::Eof);
                }
                return Ok(ExactRead::Torn);
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(VartaError::storage_error(format!(
                    "failed reading frame bytes: {e}"
                )));
            }
        }
    }
    Ok(ExactRead::Full)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::io::Cursor;

    use varta_security::EncryptionKey;

    use super::*;

    #[test]
    fn crc32_ieee_update_matches_contiguous_and_frame_roundtrip_tamper_rejected() {
        let a = b"VDBW\x02\x00\x01\x00";
        let b = b"nonce-bytes-123456789012";
        let c = b"payload-data-for-streaming-crc32-parity";
        let mut combined = Vec::new();
        combined.extend_from_slice(a);
        combined.extend_from_slice(b);
        combined.extend_from_slice(c);
        let st = crc32_ieee_update(0xffff_ffffu32, a);
        let st = crc32_ieee_update(st, b);
        let streaming = !crc32_ieee_update(st, c);
        assert_eq!(streaming, crc32_ieee(&combined));

        let payload = vec![0x5Au8; 64 * 1024 + 17];
        // Unencrypted round-trip.
        let raw = encode_frame_with_version(
            MAGIC_CHECKPOINT,
            FORMAT_VERSION_V2,
            9,
            &payload,
            128 * 1024,
            None,
        )
        .expect("encode unencrypted");
        let decoded = decode_frame_with_version(
            &mut Cursor::new(&raw),
            MAGIC_CHECKPOINT,
            FORMAT_VERSION_V2,
            128 * 1024,
            None,
        )
        .expect("decode unencrypted");
        assert_eq!(
            decoded,
            FrameRead::Ok {
                seq: 9,
                payload: payload.clone()
            }
        );

        // Encrypted round-trip + 1-bit tamper rejection.
        let key = EncryptionKey::generate();
        let cipher = AeadCipher::new(&key);
        let mut enc = encode_frame_with_version(
            MAGIC_CHECKPOINT,
            FORMAT_VERSION_V2,
            10,
            &payload,
            128 * 1024,
            Some(&cipher),
        )
        .expect("encode encrypted");
        let dec_enc = decode_frame_with_version(
            &mut Cursor::new(&enc),
            MAGIC_CHECKPOINT,
            FORMAT_VERSION_V2,
            128 * 1024,
            Some(&cipher),
        )
        .expect("decode encrypted");
        assert_eq!(dec_enc, FrameRead::Ok { seq: 10, payload });

        let last = enc.len() - 1;
        enc[last] ^= 0x01;
        let err = decode_frame_with_version(
            &mut Cursor::new(&enc),
            MAGIC_CHECKPOINT,
            FORMAT_VERSION_V2,
            128 * 1024,
            Some(&cipher),
        )
        .unwrap_err();
        assert_eq!(err.code, varta_types::ErrorCode::Corruption);
    }
}
