#![no_main]
#![forbid(unsafe_code)]

//! Wave 71 Track D — `FUZZ-SECMRK-01`
//! Covers:
//!   2. `VDBSECC1 -> VDBSECC2` upgrade parsing
//!   6. Security catalog marker parsing (`parse_security_catalog_marker`, `read_security_catalog_marker`)
//!   7. Generation & version consistency / downgrade rejection

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use serde_json::json;
use varta_security::{
    parse_security_catalog_marker, read_security_catalog_marker, AeadCipher, EncryptionKey,
    PersistedFieldMask, PersistedMaskRule, PersistedRowFieldPolicy, PersistedTenancyState,
    PersistedTenantQuota, SecretString, SecurityCatalogExtendedState, SecurityCatalogSnapshot,
    SecurityCatalogSnapshotV2, SecurityConfig, SecurityManager, NONCE_LEN, SECURITY_CATALOG_AAD,
    SECURITY_CATALOG_FORMAT_VERSION, SECURITY_CATALOG_MAGIC, SECURITY_CATALOG_V1_MARKER_BYTES,
    SECURITY_CATALOG_V2_AAD, SECURITY_CATALOG_V2_FORMAT_VERSION, SECURITY_CATALOG_V2_MAGIC,
    SECURITY_CATALOG_V2_MARKER_BYTES,
};
use varta_types::ErrorCode;

const MAX_INPUT_BYTES: usize = 65_536;
const SYNTHETIC_KEY_A: [u8; 32] = [0x51u8; 32];
const SYNTHETIC_KEY_B: [u8; 32] = [0x52u8; 32];

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static BASE_V1_SNAPSHOT: OnceLock<SecurityCatalogSnapshot> = OnceLock::new();
static BASE_V2_SNAPSHOT: OnceLock<SecurityCatalogSnapshotV2> = OnceLock::new();

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_secmrk_{tag}_{}_{id}", std::process::id()));
        if fs::create_dir(&path).is_err() {
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).ok()?;
        }
        Some(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn baseline_ext() -> SecurityCatalogExtendedState {
    SecurityCatalogExtendedState {
        tenancy: PersistedTenancyState {
            tenant_by_user: BTreeMap::from([("u1".to_string(), "t1".to_string())]),
            roles_by_user: BTreeMap::new(),
            collection_tenants: BTreeMap::from([("c1".to_string(), "t1".to_string())]),
        },
        row_policies: BTreeMap::from([(
            "c1".to_string(),
            PersistedRowFieldPolicy {
                owner_field: Some("owner".to_string()),
                row_exempt_roles: BTreeSet::from(["admin".to_string()]),
                field_masks: BTreeMap::from([(
                    "secret".to_string(),
                    PersistedFieldMask {
                        exempt_roles: BTreeSet::new(),
                        rule: PersistedMaskRule::Redact,
                    },
                )]),
            },
        )]),
        oidc: None,
        tenant_quotas: BTreeMap::from([(
            "t1".to_string(),
            PersistedTenantQuota {
                max_collections: 4,
                max_storage_bytes: 1024,
                max_concurrent_queries: 2,
            },
        )]),
    }
}

fn baseline_v1() -> &'static SecurityCatalogSnapshot {
    BASE_V1_SNAPSHOT.get_or_init(|| {
        let mgr = SecurityManager::new(SecurityConfig::default());
        let pw = SecretString::new("synthetic-test-only-12345");
        let _ = mgr
            .bootstrap_owner("fuzz_owner", &pw)
            .expect("bootstrap synthetic owner");
        mgr.export_catalog_snapshot(1).expect("export v1 snapshot")
    })
}

fn baseline_v2() -> &'static SecurityCatalogSnapshotV2 {
    BASE_V2_SNAPSHOT.get_or_init(|| {
        let mgr = SecurityManager::new(SecurityConfig::default());
        let pw = SecretString::new("synthetic-test-only-12345");
        let _ = mgr
            .bootstrap_owner("fuzz_owner", &pw)
            .expect("bootstrap synthetic owner");
        mgr.export_catalog_snapshot_v2(2, &baseline_ext())
            .expect("export v2 snapshot")
    })
}

fn seal_envelope(
    magic: &[u8; 8],
    version: u32,
    key: &EncryptionKey,
    aad: &[u8],
    plaintext: &[u8],
) -> Option<Vec<u8>> {
    let cipher = AeadCipher::new(key);
    let (nonce, ct) = cipher.seal(plaintext, aad).ok()?;
    let mut buf = Vec::with_capacity(8 + 4 + NONCE_LEN + ct.len());
    buf.extend_from_slice(magic);
    buf.extend_from_slice(&version.to_le_bytes());
    buf.extend_from_slice(&nonce);
    buf.extend_from_slice(&ct);
    Some(buf)
}

fn fuzz_marker_parsing(payload: &[u8]) {
    let parsed = parse_security_catalog_marker(payload);
    let trimmed = payload.trim_ascii();
    let expected_v1 = trimmed == SECURITY_CATALOG_V1_MARKER_BYTES.trim_ascii();
    let expected_v2 = trimmed == SECURITY_CATALOG_V2_MARKER_BYTES.trim_ascii();
    match parsed {
        Ok(1) => assert!(expected_v1, "parse_security_catalog_marker accepted non-v1 bytes"),
        Ok(2) => assert!(expected_v2, "parse_security_catalog_marker accepted non-v2 bytes"),
        Ok(other) => panic!("parse_security_catalog_marker returned invalid version {other}"),
        Err(ref e) => {
            assert_eq!(e.code, ErrorCode::Corruption);
            assert!(
                !expected_v1 && !expected_v2,
                "parse_security_catalog_marker rejected valid trimmed marker"
            );
        }
    }

    let Some(root) = TempDir::new("mrk") else {
        return;
    };
    let marker_path = root.path().join("security_catalog.initialized");
    if fs::write(&marker_path, payload).is_ok() {
        let file_res = read_security_catalog_marker(&marker_path);
        if payload.len() > 1024 {
            assert_eq!(
                file_res.unwrap_err().code,
                ErrorCode::Corruption,
                "oversized marker (>1024 B) was accepted"
            );
        } else {
            assert_eq!(
                file_res.is_ok(),
                parsed.is_ok(),
                "file marker result diverged from in-memory parser"
            );
        }
    }

    // Mutated v1/v2 prefixes/suffixes + symlink/dir checks.
    if payload.first().copied().unwrap_or(0) % 4 == 0 {
        let mut oversized = Vec::with_capacity(1025);
        oversized.extend_from_slice(SECURITY_CATALOG_V2_MARKER_BYTES);
        oversized.resize(1025, b' ');
        if fs::write(&marker_path, &oversized).is_ok() {
            assert_eq!(
                read_security_catalog_marker(&marker_path).unwrap_err().code,
                ErrorCode::Corruption
            );
        }
        let dir_marker = root.path().join("marker_dir");
        if fs::create_dir(&dir_marker).is_ok() {
            assert_eq!(
                read_security_catalog_marker(&dir_marker).unwrap_err().code,
                ErrorCode::Forbidden
            );
        }
        #[cfg(unix)]
        {
            let real_marker = root.path().join("real_marker");
            let sym_marker = root.path().join("sym_marker");
            if fs::write(&real_marker, SECURITY_CATALOG_V2_MARKER_BYTES).is_ok()
                && std::os::unix::fs::symlink(&real_marker, &sym_marker).is_ok()
            {
                assert_eq!(
                    read_security_catalog_marker(&sym_marker).unwrap_err().code,
                    ErrorCode::Forbidden
                );
            }
        }
    }
}

fn fuzz_v1_to_v2_upgrade(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("upg") else {
        return;
    };
    let v1_path = root.path().join("sec_v1.vdb");
    let v2_path = root.path().join("sec_v2.vdb");
    let Some(env) = seal_envelope(
        SECURITY_CATALOG_MAGIC,
        SECURITY_CATALOG_FORMAT_VERSION,
        key_a,
        SECURITY_CATALOG_AAD,
        payload,
    ) else {
        return;
    };
    if fs::write(&v1_path, &env).is_err() {
        return;
    }

    // Wrong key MUST fail closed.
    assert!(
        SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &v1_path, key_b)
            .is_err()
    );
    // Strict v2 loader MUST reject VDBSECC1 with UnsupportedVersion.
    assert_eq!(
        SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &v1_path, key_a)
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedVersion
    );
    // Downgrade guard min_required_version >= 2 MUST reject VDBSECC1.
    for min_ver in [2u32, 3, u32::MAX] {
        assert_eq!(
            SecurityManager::load_encrypted_catalog_any(
                SecurityConfig::default(),
                &v1_path,
                key_a,
                min_ver
            )
            .unwrap_err()
            .code,
            ErrorCode::UnsupportedVersion
        );
    }

    if let Ok(loaded_v1) =
        SecurityManager::load_encrypted_catalog_any(SecurityConfig::default(), &v1_path, key_a, 1)
    {
        assert_eq!(loaded_v1.format_version, SECURITY_CATALOG_FORMAT_VERSION);
        assert_eq!(loaded_v1.extended, SecurityCatalogExtendedState::default());

        // Simulate upgrade VDBSECC1 -> VDBSECC2.
        let next_gen = loaded_v1.generation.saturating_add(1).max(1);
        let ext = baseline_ext();
        loaded_v1
            .manager
            .save_encrypted_catalog_v2(&v2_path, key_a, next_gen, &ext)
            .expect("upgrade save_encrypted_catalog_v2");

        // Strict v1 loader MUST reject upgraded VDBSECC2.
        assert_eq!(
            SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &v2_path, key_a)
                .unwrap_err()
                .code,
            ErrorCode::Corruption
        );
        // Upgraded VDBSECC2 MUST load with min_required_version=2 and preserve gen + ext.
        let reloaded = SecurityManager::load_encrypted_catalog_any(
            SecurityConfig::default(),
            &v2_path,
            key_a,
            2,
        )
        .expect("load upgraded VDBSECC2");
        assert_eq!(reloaded.format_version, SECURITY_CATALOG_V2_FORMAT_VERSION);
        assert_eq!(reloaded.generation, next_gen);
        assert_eq!(reloaded.extended, ext);
    }
}

fn fuzz_version_and_generation_matrix(payload: &[u8], key_a: &EncryptionKey) {
    let Some(root) = TempDir::new("mat") else {
        return;
    };
    let path = root.path().join("security_catalog.vdb");

    let sel = payload.first().copied().unwrap_or(0);
    let outer_is_v2 = (sel & 1) != 0;
    let outer_ver = if payload.len() >= 5 {
        match (sel >> 1) % 5 {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => 3,
            _ => u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]),
        }
    } else {
        u32::from((sel >> 1) % 4)
    };
    let inner_ver = match (sel >> 4) % 4 {
        0 => 0u32,
        1 => 1,
        2 => 2,
        _ => 3,
    };
    let generation = if payload.len() >= 13 {
        match payload[5] % 4 {
            0 => 0u64,
            1 => 1,
            2 => u64::MAX,
            _ => u64::from_le_bytes([
                payload[5],
                payload[6],
                payload[7],
                payload[8],
                payload[9],
                payload[10],
                payload[11],
                payload[12],
            ]),
        }
    } else {
        u64::from(sel % 3)
    };
    let min_req = payload.get(13).copied().unwrap_or(1) as u32 % 5;

    let (magic, aad, expected_ver) = if outer_is_v2 {
        (
            SECURITY_CATALOG_V2_MAGIC,
            SECURITY_CATALOG_V2_AAD,
            SECURITY_CATALOG_V2_FORMAT_VERSION,
        )
    } else {
        (
            SECURITY_CATALOG_MAGIC,
            SECURITY_CATALOG_AAD,
            SECURITY_CATALOG_FORMAT_VERSION,
        )
    };

    let shape_is_v2 = payload.get(14).copied().unwrap_or(if outer_is_v2 { 1 } else { 0 }) & 1 != 0;
    let mut val = if shape_is_v2 {
        serde_json::to_value(baseline_v2()).expect("serialize baseline v2")
    } else {
        serde_json::to_value(baseline_v1()).expect("serialize baseline v1")
    };
    val["format_version"] = json!(inner_ver);
    val["generation"] = json!(generation);
    let Ok(pt) = serde_json::to_vec(&val) else {
        return;
    };
    let Some(env) = seal_envelope(magic, outer_ver, key_a, aad, &pt) else {
        return;
    };
    if fs::write(&path, &env).is_err() {
        return;
    }

    let res =
        SecurityManager::load_encrypted_catalog_any(SecurityConfig::default(), &path, key_a, min_req);

    // Fail-closed matrix invariants.
    if outer_ver != expected_ver {
        assert_eq!(
            res.unwrap_err().code,
            ErrorCode::UnsupportedVersion,
            "outer_ver={outer_ver} mismatched expected={expected_ver}"
        );
        return;
    }
    if min_req > expected_ver {
        assert_eq!(
            res.unwrap_err().code,
            ErrorCode::UnsupportedVersion,
            "downgrade min_req={min_req} > expected={expected_ver} was accepted"
        );
        return;
    }
    if inner_ver != expected_ver {
        assert!(
            res.is_err(),
            "inner_ver={inner_ver} mismatched expected={expected_ver}"
        );
        return;
    }
    if outer_is_v2 && !shape_is_v2 {
        assert_eq!(
            res.unwrap_err().code,
            ErrorCode::Corruption,
            "VDBSECC2 accepted VDBSECC1 snapshot shape"
        );
        return;
    }
    if outer_is_v2 && generation == 0 {
        assert_eq!(
            res.unwrap_err().code,
            ErrorCode::Corruption,
            "VDBSECC2 accepted generation == 0"
        );
        return;
    }
    if let Ok(loaded) = res {
        assert_eq!(loaded.format_version, expected_ver);
        assert_eq!(loaded.generation, generation);
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes(SYNTHETIC_KEY_A);
    let key_b = EncryptionKey::from_bytes(SYNTHETIC_KEY_B);
    let mode = data[0] % 3;
    let payload = &data[1..];
    match mode {
        0 => fuzz_marker_parsing(payload),
        1 => fuzz_v1_to_v2_upgrade(payload, &key_a, &key_b),
        _ => fuzz_version_and_generation_matrix(payload, &key_a),
    }
});
