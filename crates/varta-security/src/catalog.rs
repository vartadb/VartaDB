//! Encrypted persistent security catalog foundation (`W59 Track 8`).
//!
//! Serializes only Argon2id password hashes, RBAC grants, and account enabled/disabled state
//! inside an AEAD-sealed envelope bound to [`SECURITY_CATALOG_AAD`]. Active bearer tokens are
//! intentionally excluded so restarts and restores fail closed on prior sessions.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use varta_types::{Result, VartaError};

use crate::auth::{Principal, SecurityConfig, SecurityManager, StoredUser};
use crate::crypto::{AeadCipher, EncryptionKey, NONCE_LEN};

pub const SECURITY_CATALOG_MAGIC: &[u8; 8] = b"VDBSECC1";
pub const SECURITY_CATALOG_FORMAT_VERSION: u32 = 1;
pub const SECURITY_CATALOG_AAD: &[u8] = b"VDB_SEC_CATALOG:v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUserEntry {
    pub principal: Principal,
    /// Argon2id PHC string; plaintext passwords are never stored.
    pub password_hash: String,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityCatalogSnapshot {
    pub format_version: u32,
    pub generation: u64,
    pub users: BTreeMap<String, CatalogUserEntry>,
}

impl SecurityManager {
    /// Exports user credentials (Argon2id hashes only), RBAC grants, and disabled state.
    pub fn export_catalog_snapshot(&self, generation: u64) -> Result<SecurityCatalogSnapshot> {
        let guard = self.lock_inner()?;
        let users = guard
            .users
            .iter()
            .map(|(name, stored)| {
                (
                    name.clone(),
                    CatalogUserEntry {
                        principal: stored.principal.clone(),
                        password_hash: stored.password_hash.clone(),
                        disabled: stored.disabled,
                    },
                )
            })
            .collect();
        Ok(SecurityCatalogSnapshot {
            format_version: SECURITY_CATALOG_FORMAT_VERSION,
            generation,
            users,
        })
    }

    /// Saves the authoritative security catalog atomically to `path`, encrypted with `key`.
    ///
    /// Envelope layout: `magic(8) || version_u32_le(4) || nonce(12) || aead_ciphertext`.
    pub fn save_encrypted_catalog(
        &self,
        path: &Path,
        key: &EncryptionKey,
        generation: u64,
    ) -> Result<()> {
        reject_symlink_if_exists(path)?;
        let snapshot = self.export_catalog_snapshot(generation)?;
        let plaintext = serde_json::to_vec(&snapshot)
            .map_err(|e| VartaError::internal(format!("serialize security catalog: {e}")))?;

        let cipher = AeadCipher::new(key);
        let (nonce, ciphertext) = cipher.seal(&plaintext, SECURITY_CATALOG_AAD)?;

        let mut buf =
            Vec::with_capacity(SECURITY_CATALOG_MAGIC.len() + 4 + NONCE_LEN + ciphertext.len());
        buf.extend_from_slice(SECURITY_CATALOG_MAGIC);
        buf.extend_from_slice(&SECURITY_CATALOG_FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&nonce);
        buf.extend_from_slice(&ciphertext);

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| VartaError::storage_error(format!("create security catalog dir: {e}")))?;
        let tmp_path = parent.join(format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("security_catalog"),
            std::process::id()
        ));

        let mut tmp_opts = OpenOptions::new();
        tmp_opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            tmp_opts.mode(0o600);
        }
        let mut f = tmp_opts
            .open(&tmp_path)
            .map_err(|e| VartaError::storage_error(format!("open temp security catalog: {e}")))?;
        f.write_all(&buf)
            .map_err(|e| VartaError::storage_error(format!("write temp security catalog: {e}")))?;
        f.sync_all()
            .map_err(|e| VartaError::storage_error(format!("fsync temp security catalog: {e}")))?;
        drop(f);

        fs::rename(&tmp_path, path)
            .map_err(|e| VartaError::storage_error(format!("rename security catalog: {e}")))?;
        if let Ok(dir_handle) = File::open(parent) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    }

    /// Loads and verifies an encrypted security catalog into a fresh authoritative
    /// [`SecurityManager`]. Active sessions are never restored across restart/restore.
    pub fn load_encrypted_catalog(
        config: SecurityConfig,
        path: &Path,
        key: &EncryptionKey,
    ) -> Result<(Self, u64)> {
        reject_symlink_if_exists(path)?;
        let raw = fs::read(path)
            .map_err(|e| VartaError::storage_error(format!("read security catalog: {e}")))?;
        let min_len = SECURITY_CATALOG_MAGIC.len() + 4 + NONCE_LEN;
        if raw.len() < min_len {
            return Err(VartaError::corruption(
                "security catalog truncated or corrupt",
            ));
        }
        if &raw[..8] != SECURITY_CATALOG_MAGIC {
            return Err(VartaError::corruption("security catalog magic mismatch"));
        }
        let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        if version != SECURITY_CATALOG_FORMAT_VERSION {
            return Err(VartaError::unsupported(format!(
                "unsupported security catalog format version {version}"
            )));
        }
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&raw[12..12 + NONCE_LEN]);
        let ciphertext = &raw[12 + NONCE_LEN..];

        let cipher = AeadCipher::new(key);
        let plaintext = cipher.open(&nonce, ciphertext, SECURITY_CATALOG_AAD)?;
        let snapshot: SecurityCatalogSnapshot = serde_json::from_slice(&plaintext)
            .map_err(|e| VartaError::corruption(format!("decode security catalog JSON: {e}")))?;
        if snapshot.format_version != SECURITY_CATALOG_FORMAT_VERSION {
            return Err(VartaError::unsupported(format!(
                "unsupported inner security catalog version {}",
                snapshot.format_version
            )));
        }

        let manager = SecurityManager::new(config);
        {
            let mut guard = manager.lock_inner()?;
            for (name, entry) in snapshot.users {
                guard.users.insert(
                    name,
                    StoredUser {
                        principal: entry.principal,
                        password_hash: entry.password_hash,
                        disabled: entry.disabled,
                    },
                );
            }
        }
        let _ = &manager;
        Ok((manager, snapshot.generation))
    }
}

fn reject_symlink_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(VartaError::forbidden(
            "security catalog path must not be a symlink",
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}
