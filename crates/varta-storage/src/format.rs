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

/// Computes standard IEEE CRC-32 checksum without external dependencies.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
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

    let (flags, nonce, payload) = match cipher {
        Some(c) => {
            // Ciphertext length is plaintext.len() + 16-byte Poly1305 tag.
            let ct_len = plaintext.len().saturating_add(16);
            let ct_len_u32 = u32::try_from(ct_len).map_err(|_| {
                VartaError::resource_limit("encrypted frame payload exceeds u32::MAX")
            })?;
            let aad = build_aad(magic, version, FLAG_ENCRYPTED, seq, ct_len_u32);
            let (nonce, ct) = c.seal(plaintext, &aad)?;
            (FLAG_ENCRYPTED, nonce, ct)
        }
        None => (0u8, [0u8; NONCE_LEN], plaintext.to_vec()),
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

    // Compute CRC32 over header prefix (0..20), nonce (20..44), and payload.
    let crc = {
        let mut buf = Vec::with_capacity(20 + NONCE_LEN + payload.len());
        buf.extend_from_slice(&out[0..20]);
        buf.extend_from_slice(&nonce);
        buf.extend_from_slice(&payload);
        crc32_ieee(&buf)
    };
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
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

    // Verify CRC32 integrity first.
    let actual_crc = {
        let mut buf = Vec::with_capacity(20 + NONCE_LEN + payload.len());
        buf.extend_from_slice(&header[0..20]);
        buf.extend_from_slice(&nonce);
        buf.extend_from_slice(&payload);
        crc32_ieee(&buf)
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
