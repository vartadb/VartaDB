#![no_main]
#![forbid(unsafe_code)]

//! Wave 71 Track D — `FUZZ-SECCAT-01`
//! Covers:
//!   1. `VDBSECC2` security catalog decoder (`load_encrypted_catalog_v2`, `load_encrypted_catalog_any`)
//!   3. Corrupt or truncated catalog headers (`magic`, `version`, `nonce`, ciphertext len)
//!   4. Encrypted catalog authentication failures (wrong key, bit-flip, AAD mismatch, symlink/dir)
//!   5. Malformed quota (`tenant_quotas`) & policy (`row_policies`) / tenancy / OIDC records

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use serde_json::json;
use varta_security::{
    AeadCipher, EncryptionKey, PersistedFieldMask, PersistedJwksTrustAnchor, PersistedMaskRule,
    PersistedOidcState, PersistedRowFieldPolicy, PersistedTenancyState, PersistedTenantQuota,
    SecretString, SecurityCatalogExtendedState, SecurityCatalogSnapshotV2, SecurityConfig,
    SecurityManager, ZeroizingString, MAX_SECURITY_CATALOG_MASKS_PER_POLICY,
    MAX_SECURITY_CATALOG_OIDC_ROLES, MAX_SECURITY_CATALOG_ROLES_PER_USER, NONCE_LEN,
    SECURITY_CATALOG_AAD, SECURITY_CATALOG_FORMAT_VERSION, SECURITY_CATALOG_MAGIC,
    SECURITY_CATALOG_V2_AAD, SECURITY_CATALOG_V2_FORMAT_VERSION, SECURITY_CATALOG_V2_MAGIC,
};
use varta_types::ErrorCode;

const MAX_INPUT_BYTES: usize = 65_536;
const SYNTHETIC_KEY_A: [u8; 32] = [0x41u8; 32];
const SYNTHETIC_KEY_B: [u8; 32] = [0x42u8; 32];
const SYNTHETIC_B64_32: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
const SYNTHETIC_B64_31: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHw==";
const SYNTHETIC_B64_33: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyAh";

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static BASE_V2_SNAPSHOT: OnceLock<SecurityCatalogSnapshotV2> = OnceLock::new();

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vfz_secc2_{tag}_{}_{id}", std::process::id()));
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

fn baseline_extended() -> SecurityCatalogExtendedState {
    SecurityCatalogExtendedState {
        tenancy: PersistedTenancyState {
            tenant_by_user: BTreeMap::from([("fuzz_owner".to_string(), "tenant_a".to_string())]),
            roles_by_user: BTreeMap::from([(
                "fuzz_owner".to_string(),
                BTreeSet::from(["admin".to_string()]),
            )]),
            collection_tenants: BTreeMap::from([("orders".to_string(), "tenant_a".to_string())]),
        },
        row_policies: BTreeMap::from([(
            "orders".to_string(),
            PersistedRowFieldPolicy {
                owner_field: Some("owner_id".to_string()),
                row_exempt_roles: BTreeSet::from(["admin".to_string()]),
                field_masks: BTreeMap::from([(
                    "email".to_string(),
                    PersistedFieldMask {
                        exempt_roles: BTreeSet::from(["auditor".to_string()]),
                        rule: PersistedMaskRule::PartialEmail,
                    },
                )]),
            },
        )]),
        oidc: Some(PersistedOidcState {
            issuer: "https://issuer.example.invalid".to_string(),
            audience: "vartadb-fuzz".to_string(),
            hmac_secret_b64: Some(ZeroizingString::new(SYNTHETIC_B64_32)),
            jwks_trust_anchor: Some(PersistedJwksTrustAnchor {
                jwks_uri: "https://issuer.example.invalid/.well-known/jwks.json".to_string(),
                pinned_kids: BTreeSet::from(["k1".to_string()]),
                allowed_algs: BTreeSet::from(["RS256".to_string()]),
                max_clock_skew_secs: 60,
            }),
            role_grants: BTreeMap::new(),
        }),
        tenant_quotas: BTreeMap::from([(
            "tenant_a".to_string(),
            PersistedTenantQuota {
                max_collections: 16,
                max_storage_bytes: 1_048_576,
                max_concurrent_queries: 8,
            },
        )]),
    }
}

fn baseline_v2_snapshot() -> &'static SecurityCatalogSnapshotV2 {
    BASE_V2_SNAPSHOT.get_or_init(|| {
        let mgr = SecurityManager::new(SecurityConfig::default());
        let pw = SecretString::new("synthetic-test-only-12345");
        let _ = mgr
            .bootstrap_owner("fuzz_owner", &pw)
            .expect("bootstrap synthetic fuzz owner");
        mgr.export_catalog_snapshot_v2(1, &baseline_extended())
            .expect("export baseline v2 snapshot")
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

fn take_utf8_lossy(data: &[u8], max_len: usize) -> String {
    let end = data.len().min(max_len);
    String::from_utf8_lossy(&data[..end]).into_owned()
}

fn fuzz_raw_bytes(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    // Fast in-memory serde paths before touching filesystem.
    let _ = serde_json::from_slice::<SecurityCatalogSnapshotV2>(payload);
    let _ = serde_json::from_slice::<PersistedTenantQuota>(payload);
    let _ = serde_json::from_slice::<PersistedRowFieldPolicy>(payload);
    let _ = serde_json::from_slice::<PersistedTenancyState>(payload);
    let _ = serde_json::from_slice::<PersistedOidcState>(payload);

    let Some(root) = TempDir::new("raw") else {
        return;
    };
    let path = root.path().join("security_catalog.vdb");
    if fs::write(&path, payload).is_err() {
        return;
    }

    let _ = SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_a);
    let _ = SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_b);
    let _ = SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &path, key_a);
    for min_ver in [0u32, 1, 2, 3] {
        let res = SecurityManager::load_encrypted_catalog_any(
            SecurityConfig::default(),
            &path,
            key_a,
            min_ver,
        );
        if let Ok(loaded) = res {
            assert!(
                loaded.format_version >= min_ver,
                "load_encrypted_catalog_any bypassed min_required_version={min_ver}"
            );
            assert!(loaded.format_version == 1 || loaded.format_version == 2);
            if loaded.format_version == 2 {
                assert!(loaded.generation >= 1);
            }
        }
    }
}

fn fuzz_wrapped_v2_json(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("wrap") else {
        return;
    };
    let path = root.path().join("security_catalog.vdb");
    let Some(env) = seal_envelope(
        SECURITY_CATALOG_V2_MAGIC,
        SECURITY_CATALOG_V2_FORMAT_VERSION,
        key_a,
        SECURITY_CATALOG_V2_AAD,
        payload,
    ) else {
        return;
    };
    if fs::write(&path, &env).is_err() {
        return;
    }

    // Wrong key MUST always fail closed.
    let wrong = SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_b);
    assert!(wrong.is_err(), "wrong key decrypted VDBSECC2 envelope");

    // Legacy v1-only loader MUST reject VDBSECC2 magic.
    let v1_err = SecurityManager::load_encrypted_catalog(SecurityConfig::default(), &path, key_a);
    assert!(
        v1_err.is_err(),
        "load_encrypted_catalog accepted VDBSECC2 magic"
    );

    if let Ok(loaded) =
        SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_a)
    {
        assert_eq!(loaded.format_version, SECURITY_CATALOG_V2_FORMAT_VERSION);
        assert!(loaded.generation >= 1);
        for (k, v) in &loaded.extended.tenancy.tenant_by_user {
            assert!(!k.trim().is_empty() && !v.trim().is_empty());
        }
        for (k, roles) in &loaded.extended.tenancy.roles_by_user {
            assert!(!k.trim().is_empty());
            assert!(roles.len() <= MAX_SECURITY_CATALOG_ROLES_PER_USER);
            assert!(roles.iter().all(|r| !r.trim().is_empty()));
        }
        for (k, v) in &loaded.extended.tenancy.collection_tenants {
            assert!(!k.trim().is_empty() && !v.trim().is_empty());
        }
        for (coll, pol) in &loaded.extended.row_policies {
            assert!(!coll.trim().is_empty());
            if let Some(ref owner) = pol.owner_field {
                assert!(!owner.trim().is_empty());
            }
            assert!(pol.row_exempt_roles.iter().all(|r| !r.trim().is_empty()));
            assert!(pol.field_masks.len() <= MAX_SECURITY_CATALOG_MASKS_PER_POLICY);
            for (field, mask) in &pol.field_masks {
                assert!(!field.trim().is_empty());
                assert!(mask.exempt_roles.iter().all(|r| !r.trim().is_empty()));
            }
        }
        for tenant in loaded.extended.tenant_quotas.keys() {
            assert!(!tenant.trim().is_empty());
        }
        if let Some(ref oidc) = loaded.extended.oidc {
            assert!(!oidc.issuer.trim().is_empty() && !oidc.audience.trim().is_empty());
            assert!(oidc.role_grants.len() <= MAX_SECURITY_CATALOG_OIDC_ROLES);
            let verifier_res = oidc.to_verifier().expect("validated oidc must reconstruct");
            if oidc.hmac_secret_b64.is_some() {
                assert!(verifier_res.0.is_some() && verifier_res.1.is_none());
            } else {
                assert!(verifier_res.0.is_none() && verifier_res.1.is_some());
            }
        }

        // Round-trip save/reload with key_a and verify wrong key rejects.
        let rt_path = root.path().join("rt.vdb");
        loaded
            .manager
            .save_encrypted_catalog_v2(&rt_path, key_a, loaded.generation, &loaded.extended)
            .expect("round-trip save_encrypted_catalog_v2");
        assert!(
            SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &rt_path, key_b)
                .is_err(),
            "wrong key decrypted round-tripped VDBSECC2"
        );
        let reloaded =
            SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &rt_path, key_a)
                .expect("round-trip load_encrypted_catalog_v2");
        assert_eq!(reloaded.generation, loaded.generation);
        assert_eq!(reloaded.extended, loaded.extended);
    }
}

fn fuzz_header_and_auth_mutations(payload: &[u8], key_a: &EncryptionKey, key_b: &EncryptionKey) {
    let Some(root) = TempDir::new("hdr") else {
        return;
    };
    let path = root.path().join("security_catalog.vdb");
    let snap = baseline_v2_snapshot();
    let Ok(base_pt) = serde_json::to_vec(snap) else {
        return;
    };
    let Some(valid_env) = seal_envelope(
        SECURITY_CATALOG_V2_MAGIC,
        SECURITY_CATALOG_V2_FORMAT_VERSION,
        key_a,
        SECURITY_CATALOG_V2_AAD,
        &base_pt,
    ) else {
        return;
    };

    let submode = payload.first().copied().unwrap_or(0) % 6;
    let body = payload.get(1..).unwrap_or(&[]);

    match submode {
        0 => {
            // Truncation at arbitrary offsets (header, version, nonce, ciphertext, tag).
            let cut = if body.len() >= 2 {
                (u16::from_le_bytes([body[0], body[1]]) as usize) % valid_env.len()
            } else {
                0
            };
            let _ = fs::write(&path, &valid_env[..cut]);
            let res =
                SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_a);
            assert!(res.is_err(), "truncated VDBSECC2 (len={cut}) was accepted");
        }
        1 => {
            // Bit-flip anywhere in envelope (magic/version/nonce/ciphertext/tag).
            let mut mutated = valid_env.clone();
            if mutated.len() > 1 {
                let raw_idx = if body.len() >= 2 {
                    u16::from_le_bytes([body[0], body[1]]) as usize
                } else {
                    12
                };
                let idx = raw_idx % mutated.len();
                let mask = body.get(2).copied().unwrap_or(1).max(1);
                mutated[idx] ^= mask;
                let _ = fs::write(&path, &mutated);
                let res = SecurityManager::load_encrypted_catalog_v2(
                    SecurityConfig::default(),
                    &path,
                    key_a,
                );
                assert!(
                    res.is_err(),
                    "bit-flipped VDBSECC2 at byte {idx} (mask={mask:#x}) was accepted"
                );
            }
        }
        2 => {
            // Wrong magic or wrong header version.
            let mut mutated = valid_env.clone();
            let mut magic_mutated = false;
            let mut version_mutated = false;
            if body.len() >= 8 && &body[..8] != SECURITY_CATALOG_V2_MAGIC {
                mutated[..8].copy_from_slice(&body[..8]);
                magic_mutated = true;
            } else {
                mutated[..8].copy_from_slice(SECURITY_CATALOG_MAGIC);
                magic_mutated = true;
            }
            if body.len() >= 12 {
                let ver = u32::from_le_bytes([body[8], body[9], body[10], body[11]]);
                if ver != SECURITY_CATALOG_V2_FORMAT_VERSION {
                    mutated[8..12].copy_from_slice(&ver.to_le_bytes());
                    version_mutated = true;
                }
            }
            if magic_mutated || version_mutated {
                let _ = fs::write(&path, &mutated);
                let res = SecurityManager::load_encrypted_catalog_v2(
                    SecurityConfig::default(),
                    &path,
                    key_a,
                );
                assert!(res.is_err(), "mutated header VDBSECC2 was accepted");
            }
        }
        3 => {
            // AAD mismatch: v1 AAD or fuzz-mutated AAD under VDBSECC2 header.
            let aad: &[u8] = if body.is_empty() || body == SECURITY_CATALOG_V2_AAD {
                SECURITY_CATALOG_AAD
            } else {
                &body[..body.len().min(64)]
            };
            if let Some(bad_env) = seal_envelope(
                SECURITY_CATALOG_V2_MAGIC,
                SECURITY_CATALOG_V2_FORMAT_VERSION,
                key_a,
                aad,
                &base_pt,
            ) {
                let _ = fs::write(&path, &bad_env);
                assert!(
                    SecurityManager::load_encrypted_catalog_v2(
                        SecurityConfig::default(),
                        &path,
                        key_a
                    )
                    .is_err(),
                    "VDBSECC2 envelope with mismatched AAD was accepted"
                );
            }
            // Also test v2 AAD under VDBSECC1 header.
            if let Some(cross_env) = seal_envelope(
                SECURITY_CATALOG_MAGIC,
                SECURITY_CATALOG_FORMAT_VERSION,
                key_a,
                SECURITY_CATALOG_V2_AAD,
                &base_pt,
            ) {
                let _ = fs::write(&path, &cross_env);
                assert!(
                    SecurityManager::load_encrypted_catalog(
                        SecurityConfig::default(),
                        &path,
                        key_a
                    )
                    .is_err(),
                    "VDBSECC1 envelope with v2 AAD was accepted"
                );
            }
        }
        4 => {
            // Trailing garbage appended after valid tag + wrong key test.
            let mut mutated = valid_env.clone();
            let extra = if body.is_empty() { &[0u8][..] } else { &body[..body.len().min(64)] };
            mutated.extend_from_slice(extra);
            let _ = fs::write(&path, &mutated);
            assert!(
                SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_a)
                    .is_err(),
                "VDBSECC2 with trailing bytes was accepted"
            );
            let _ = fs::write(&path, &valid_env);
            let wk =
                SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_b);
            assert_eq!(wk.unwrap_err().code, ErrorCode::Corruption);
        }
        _ => {
            // Symlink and directory paths must fail closed with Forbidden.
            let dir_path = root.path().join("as_dir.vdb");
            if fs::create_dir(&dir_path).is_ok() {
                let err = SecurityManager::load_encrypted_catalog_v2(
                    SecurityConfig::default(),
                    &dir_path,
                    key_a,
                )
                .unwrap_err();
                assert_eq!(err.code, ErrorCode::Forbidden);
            }
            #[cfg(unix)]
            {
                let real_path = root.path().join("real.vdb");
                let sym_path = root.path().join("sym.vdb");
                if fs::write(&real_path, &valid_env).is_ok()
                    && std::os::unix::fs::symlink(&real_path, &sym_path).is_ok()
                {
                    let err = SecurityManager::load_encrypted_catalog_v2(
                        SecurityConfig::default(),
                        &sym_path,
                        key_a,
                    )
                    .unwrap_err();
                    assert_eq!(err.code, ErrorCode::Forbidden);
                }
            }
        }
    }
}

fn fuzz_structured_quota_and_policy(payload: &[u8], key_a: &EncryptionKey) {
    let Some(root) = TempDir::new("struct") else {
        return;
    };
    let path = root.path().join("security_catalog.vdb");
    let flags = payload.first().copied().unwrap_or(0);
    let sel = payload.get(1).copied().unwrap_or(0);
    let body = payload.get(2..).unwrap_or(&[]);

    let mut val = match serde_json::to_value(baseline_v2_snapshot()) {
        Ok(v) => v,
        Err(_) => return,
    };

    let mut expect_err = false;
    let mut expect_code: Option<ErrorCode> = None;

    match sel % 7 {
        0 => {
            // Malformed tenant_quotas record.
            let tenant_id = match flags % 4 {
                0 => String::new(),
                1 => "   \t\n".to_string(),
                2 => take_utf8_lossy(body, 64),
                _ => "tenant_fuzz".to_string(),
            };
            if tenant_id.trim().is_empty() {
                expect_err = true;
            }
            let max_collections = match (flags >> 2) % 4 {
                0 => json!(0),
                1 => json!(usize::MAX),
                2 => json!(-1),
                _ => json!(body.first().copied().unwrap_or(1) as usize),
            };
            if (flags >> 2) % 4 == 2 {
                expect_err = true;
            }
            let max_storage = if (flags & 0x10) != 0 {
                json!(u64::MAX)
            } else {
                json!(4096u64)
            };
            let max_queries = if (flags & 0x20) != 0 {
                json!(0usize)
            } else {
                json!(4usize)
            };
            let mut quota_obj = json!({
                "max_collections": max_collections,
                "max_storage_bytes": max_storage,
                "max_concurrent_queries": max_queries,
            });
            if (flags & 0x40) != 0 {
                quota_obj["extra_field"] = json!(true);
                expect_err = true;
            }
            let mut qmap = serde_json::Map::new();
            qmap.insert(tenant_id, quota_obj);
            val["tenant_quotas"] = serde_json::Value::Object(qmap);
        }
        1 => {
            // Malformed row_policies record.
            let coll = match flags % 3 {
                0 => String::new(),
                1 => "  ".to_string(),
                _ => "orders".to_string(),
            };
            let owner_field = match (flags >> 2) % 3 {
                0 => json!("   "),
                1 => json!(null),
                _ => json!(take_utf8_lossy(body, 32)),
            };
            if coll.trim().is_empty()
                || owner_field.as_str().is_some_and(|s| s.trim().is_empty())
            {
                expect_err = true;
            }
            let rule = match (flags >> 4) % 4 {
                0 => "redact",
                1 => "partial_email",
                2 => "nullify",
                _ => {
                    expect_err = true;
                    "bogus_rule"
                }
            };
            let exempt_role = if (flags & 0x40) != 0 {
                expect_err = true;
                "  "
            } else {
                "auditor"
            };
            let mut pol = json!({
                "owner_field": owner_field,
                "row_exempt_roles": [if (flags & 0x80) != 0 { expect_err = true; "" } else { "admin" }],
                "field_masks": {
                    "email": {
                        "exempt_roles": [exempt_role],
                        "rule": rule
                    }
                }
            });
            if flags == 0x55 {
                pol["unknown_policy_key"] = json!(1);
                expect_err = true;
            }
            let mut pmap = serde_json::Map::new();
            pmap.insert(coll, pol);
            val["row_policies"] = serde_json::Value::Object(pmap);
        }
        2 => {
            // Malformed OIDC secret / issuer / audience / JWKS anchor.
            let secret = match flags % 5 {
                0 => json!("not-valid-base64!!!"),
                1 => json!(SYNTHETIC_B64_31),
                2 => json!(SYNTHETIC_B64_33),
                3 => json!(null),
                _ => json!(SYNTHETIC_B64_32),
            };
            if matches!(flags % 5, 0..=2) {
                expect_err = true;
            }
            let issuer = if (flags & 0x10) != 0 {
                expect_err = true;
                "   "
            } else {
                "https://issuer.example.invalid"
            };
            let jwks_uri = if (flags & 0x20) != 0 {
                expect_err = true;
                ""
            } else {
                "https://issuer.example.invalid/jwks"
            };
            val["oidc"] = json!({
                "issuer": issuer,
                "audience": "vartadb-fuzz",
                "hmac_secret_b64": secret,
                "jwks_trust_anchor": {
                    "jwks_uri": jwks_uri,
                    "pinned_kids": ["k1"],
                    "allowed_algs": ["RS256"],
                    "max_clock_skew_secs": 30
                },
                "role_grants": {}
            });
        }
        3 => {
            // Malformed tenancy maps.
            let bad = take_utf8_lossy(body, 24);
            let k = if (flags & 1) != 0 {
                expect_err = true;
                " ".to_string()
            } else {
                bad.clone()
            };
            let v = if (flags & 2) != 0 {
                expect_err = true;
                String::new()
            } else {
                "tenant_x".to_string()
            };
            if k.trim().is_empty() || v.trim().is_empty() {
                expect_err = true;
            }
            let mut tbu = serde_json::Map::new();
            tbu.insert(k.clone(), json!(v.clone()));
            let mut rbu = serde_json::Map::new();
            rbu.insert(
                k.clone(),
                json!([if (flags & 4) != 0 {
                    expect_err = true;
                    ""
                } else {
                    "reader"
                }]),
            );
            let mut ct = serde_json::Map::new();
            ct.insert(k, json!(v));
            val["tenancy"] = json!({
                "tenant_by_user": serde_json::Value::Object(tbu),
                "roles_by_user": serde_json::Value::Object(rbu),
                "collection_tenants": serde_json::Value::Object(ct)
            });
        }
        4 => {
            // Resource limit bounds: > MAX_ROLES_PER_USER, > MAX_MASKS_PER_POLICY, > MAX_OIDC_ROLES.
            expect_err = true;
            expect_code = Some(ErrorCode::ResourceLimit);
            match flags % 3 {
                0 => {
                    let roles: Vec<String> = (0..=MAX_SECURITY_CATALOG_ROLES_PER_USER)
                        .map(|i| format!("r{i}"))
                        .collect();
                    val["tenancy"]["roles_by_user"] = json!({ "fuzz_owner": roles });
                }
                1 => {
                    let mut masks = serde_json::Map::new();
                    for i in 0..=MAX_SECURITY_CATALOG_MASKS_PER_POLICY {
                        masks.insert(
                            format!("f{i}"),
                            json!({ "exempt_roles": [], "rule": "redact" }),
                        );
                    }
                    val["row_policies"]["orders"]["field_masks"] = serde_json::Value::Object(masks);
                }
                _ => {
                    let mut rg = serde_json::Map::new();
                    for i in 0..=MAX_SECURITY_CATALOG_OIDC_ROLES {
                        rg.insert(format!("role{i}"), json!({}));
                    }
                    val["oidc"]["role_grants"] = serde_json::Value::Object(rg);
                }
            }
        }
        5 => {
            // Top-level unknown field (`deny_unknown_fields`).
            expect_err = true;
            expect_code = Some(ErrorCode::Corruption);
            val["rogue_top_level"] = json!(take_utf8_lossy(body, 16));
        }
        _ => {
            // Direct save_encrypted_catalog_v2 negative checks (gen=0 and blank quota key).
            let mgr = SecurityManager::new(SecurityConfig::default());
            let ext = baseline_extended();
            let err0 = mgr
                .save_encrypted_catalog_v2(&path, key_a, 0, &ext)
                .unwrap_err();
            assert_eq!(err0.code, ErrorCode::InvalidQuery);
            let mut bad_ext = ext;
            bad_ext.tenant_quotas.insert(
                "   ".to_string(),
                PersistedTenantQuota {
                    max_collections: 1,
                    max_storage_bytes: 1,
                    max_concurrent_queries: 1,
                },
            );
            let err1 = mgr
                .save_encrypted_catalog_v2(&path, key_a, 1, &bad_ext)
                .unwrap_err();
            assert_eq!(err1.code, ErrorCode::Corruption);
            return;
        }
    }

    let Ok(pt) = serde_json::to_vec(&val) else {
        return;
    };
    let Some(env) = seal_envelope(
        SECURITY_CATALOG_V2_MAGIC,
        SECURITY_CATALOG_V2_FORMAT_VERSION,
        key_a,
        SECURITY_CATALOG_V2_AAD,
        &pt,
    ) else {
        return;
    };
    if fs::write(&path, &env).is_err() {
        return;
    }

    let res = SecurityManager::load_encrypted_catalog_v2(SecurityConfig::default(), &path, key_a);
    if expect_err {
        let err = res.expect_err("malformed structured VDBSECC2 snapshot was accepted");
        if let Some(code) = expect_code {
            assert_eq!(err.code, code);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_BYTES {
        return;
    }
    let key_a = EncryptionKey::from_bytes(SYNTHETIC_KEY_A);
    let key_b = EncryptionKey::from_bytes(SYNTHETIC_KEY_B);
    let mode = data[0] % 4;
    let payload = &data[1..];
    match mode {
        0 => fuzz_raw_bytes(payload, &key_a, &key_b),
        1 => fuzz_wrapped_v2_json(payload, &key_a, &key_b),
        2 => fuzz_header_and_auth_mutations(payload, &key_a, &key_b),
        _ => fuzz_structured_quota_and_policy(payload, &key_a),
    }
});
