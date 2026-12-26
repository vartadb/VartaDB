//! At-rest AEAD encryption (XChaCha20-Poly1305) and protected key file loading.

use std::fs;
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;
use varta_types::{Result, VartaError};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Size in bytes of a 256-bit AEAD encryption key.
pub const KEY_LEN: usize = 32;
/// Size in bytes of a 192-bit XChaCha20-Poly1305 nonce.
pub const NONCE_LEN: usize = 24;

/// Fills `buf` with cryptographically secure random bytes from the OS CSPRNG.
///
/// Fails closed with `ErrorCode::Internal` if the OS CSPRNG reports an error; never falls
/// back to a deterministic or non-cryptographic PRNG.
pub fn try_fill_os_random(buf: &mut [u8]) -> Result<()> {
    OsRng
        .try_fill_bytes(buf)
        .map_err(|_| VartaError::internal("OS CSPRNG unavailable"))
}

/// Zeroizing 256-bit master encryption key.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct EncryptionKey {
    bytes: [u8; KEY_LEN],
}

impl std::fmt::Debug for EncryptionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EncryptionKey([REDACTED])")
    }
}

impl EncryptionKey {
    /// Wraps a raw 32-byte key.
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self { bytes }
    }

    /// Generates a new random 256-bit key from the OS CSPRNG.
    pub fn generate() -> Self {
        let mut bytes = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut bytes);
        Self { bytes }
    }

    /// Returns a reference to the raw key bytes.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.bytes
    }

    /// Loads a 32-byte encryption key from a protected regular file (rejecting symlinks
    /// and overly permissive Unix file permissions).
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let meta = fs::symlink_metadata(path).map_err(|e| {
            VartaError::storage_error(format!("cannot stat key file '{}': {e}", path.display()))
        })?;
        if meta.file_type().is_symlink() {
            return Err(VartaError::forbidden(format!(
                "key file '{}' must not be a symlink",
                path.display()
            )));
        }
        if !meta.is_file() {
            return Err(VartaError::forbidden(format!(
                "key file '{}' must be a regular file",
                path.display()
            )));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(VartaError::forbidden(format!(
                    "key file '{}' has insecure permissions {:03o}; expected 0600 or stricter",
                    path.display(),
                    mode
                )));
            }
        }

        let raw = fs::read(path).map_err(|e| {
            VartaError::storage_error(format!("cannot read key file '{}': {e}", path.display()))
        })?;
        if raw.len() != KEY_LEN {
            return Err(VartaError::corruption(format!(
                "key file '{}' must be exactly {KEY_LEN} bytes, got {}",
                path.display(),
                raw.len()
            )));
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&raw);
        Ok(Self { bytes: arr })
    }
}

/// Authenticated encryption wrapper using `XChaCha20-Poly1305` and OS CSPRNG nonces.
pub struct AeadCipher {
    cipher: XChaCha20Poly1305,
}

impl std::fmt::Debug for AeadCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AeadCipher(XChaCha20Poly1305)")
    }
}

impl AeadCipher {
    /// Initializes an [`AeadCipher`] from an [`EncryptionKey`].
    pub fn new(key: &EncryptionKey) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.as_bytes().into()),
        }
    }

    /// Encrypts `plaintext` with `aad` and a fresh 24-byte OS CSPRNG nonce.
    /// Returns `(nonce, ciphertext_with_tag)`.
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<([u8; NONCE_LEN], Vec<u8>)> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = XNonce::from_slice(&nonce_bytes);
        let ct = self
            .cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| VartaError::internal("AEAD encryption failed"))?;
        Ok((nonce_bytes, ct))
    }

    /// Decrypts and authenticates `ciphertext` using `nonce` and `aad`.
    /// Fails closed with `ErrorCode::Corruption` on wrong key or tampering.
    pub fn open(
        &self,
        nonce_bytes: &[u8; NONCE_LEN],
        ciphertext: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>> {
        let nonce = XNonce::from_slice(nonce_bytes);
        self.cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| {
                VartaError::corruption("AEAD authentication failed (wrong key or tampered data)")
            })
    }
}
