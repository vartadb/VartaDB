#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use varta_core::{
    parse_vql_contract_def, ContractAccess, ContractFieldSpec, DurabilityMode, Engine,
    EngineConfig, PolicyLimits, ProvisionalStreamEvent, QueryContractDef, QueryLanguage,
};
use varta_ir::IrEffect;
use varta_query::{ExecutionLimits, Params, QueryOutput};
use varta_security::{Credentials, Permission, SecretString};
use varta_types::{ErrorCode, FieldType, Value};

async fn setup_engine_with_customers(
) -> (Engine, varta_security::Principal, varta_security::Principal) {
    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Memory,
        ..EngineConfig::default()
    })
    .await
    .expect("open engine");

    let admin_pw = SecretString::new("AdminPass123!");
    let admin = engine
        .bootstrap_owner("admin", &admin_pw)
        .expect("bootstrap");

    let reader_pw = SecretString::new("ReaderPass123!");
    let mut reader_perms = BTreeSet::new();
    reader_perms.insert(Permission::Read);
    let mut reader_grants = BTreeMap::new();
    reader_grants.insert("*".to_string(), reader_perms);
    engine
        .security()
        .create_user(&admin, "reader", &reader_pw, reader_grants, "admin")
        .expect("create reader");

    let reader_sess = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pw,
        })
        .await
        .expect("auth reader");
    let reader = reader_sess.principal().clone();

    let admin_sess = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: admin_pw,
        })
        .await
        .expect("auth admin");

    admin_sess
        .query("create collection customers", Params::new())
        .await
        .expect("create collection");
    for (id, name, age) in [
        ("c1", "Ayu", 22),
        ("c2", "Budi", 28),
        ("c3", "Citra", 35),
        ("c4", "Dewi", 19),
    ] {
        admin_sess
            .query(
                &format!(r#"customers.insert({{"_id": "{id}", "name": "{name}", "age": {age}}})"#),
                Params::new(),
            )
            .await
            .expect("insert");
    }

    (engine, admin, reader)
}

#[tokio::test]
async fn s06_contract_registration_immutability_optional_nullable_and_audit() {
    let (engine, admin, reader) = setup_engine_with_customers().await;

    let vql_src = r#"
query get_customers(min_age: int) -> List<{name: string, age: int}>:
    contract:
        access = read_only
        timeout = 500ms
        memory = 16MiB
        max_rows = 10
        max_scanned_rows = 100
    customers.where(age >= $min_age).sort(age desc).select(name, age)
"#;
    let def_v1 = parse_vql_contract_def(vql_src, 1).expect("parse vql contract");

    // Non-admin cannot register a contract.
    let err = engine
        .register_query_contract(&reader, def_v1.clone())
        .expect_err("reader registration must fail");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // Admin registers v1.
    let info = engine
        .register_query_contract(&admin, def_v1.clone())
        .expect("register v1");
    assert_eq!(info.name, "get_customers");
    assert_eq!(info.version, 1);
    assert_eq!(info.effect, IrEffect::Read);

    // Re-registering v1 fails (immutable versions).
    let dup = engine
        .register_query_contract(&admin, def_v1)
        .expect_err("duplicate version must fail");
    assert_eq!(dup.code, ErrorCode::AlreadyExists);

    // Invoke v1 as reader.
    let mut params = Params::new();
    params.insert("min_age".to_string(), Value::Int(25));
    let res = engine
        .execute_query_contract(&reader, "get_customers", 1, &params)
        .expect("execute v1");
    assert_eq!(res.stats.scanned_rows, 4);
    assert_eq!(res.stats.returned_rows, 2);
    assert!(res.stats.plan_revalidated);
    assert_eq!(res.audit_fingerprint.len(), 64);

    // Verify chained audit log captured contract_execute with the fingerprint.
    let audit = engine.audit_chain_entries().expect("audit");
    assert!(audit.iter().any(|e| {
        e.action == "contract_execute"
            && e.target.as_deref() == Some("get_customers@v1")
            && e.outcome == res.audit_fingerprint
    }));

    // Register v2 with distinct optional vs nullable parameters.
    let mut p_schema = BTreeMap::new();
    p_schema.insert(
        "min_age".to_string(),
        ContractFieldSpec::required(FieldType::Int),
    );
    p_schema.insert(
        "opt_tag".to_string(),
        ContractFieldSpec::optional(FieldType::String),
    );
    p_schema.insert(
        "null_note".to_string(),
        ContractFieldSpec::nullable(FieldType::String),
    );
    let mut out_schema = BTreeMap::new();
    out_schema.insert(
        "name".to_string(),
        ContractFieldSpec::required(FieldType::String),
    );
    out_schema.insert(
        "age".to_string(),
        ContractFieldSpec::required(FieldType::Int),
    );

    engine
        .register_query_contract(
            &admin,
            QueryContractDef {
                name: "get_customers".to_string(),
                version: 2,
                language: QueryLanguage::VartaQl,
                body: "customers.where(age >= $min_age).select(name, age)".to_string(),
                params_schema: p_schema,
                output_schema: out_schema,
                strict_output: true,
                access: ContractAccess::ReadOnly,
                limits: PolicyLimits::default(),
            },
        )
        .expect("register v2");

    // Omitting required nullable param fails; passing Null to nullable param succeeds;
    // omitting optional param succeeds; passing Null to non-nullable optional param fails.
    let mut bad_missing_nullable = Params::new();
    bad_missing_nullable.insert("min_age".to_string(), Value::Int(25));
    assert_eq!(
        engine
            .execute_query_contract(&reader, "get_customers", 2, &bad_missing_nullable)
            .expect_err("missing required nullable param")
            .code,
        ErrorCode::InvalidQuery
    );

    let mut bad_null_for_non_nullable = Params::new();
    bad_null_for_non_nullable.insert("min_age".to_string(), Value::Int(25));
    bad_null_for_non_nullable.insert("null_note".to_string(), Value::Null);
    bad_null_for_non_nullable.insert("opt_tag".to_string(), Value::Null);
    assert_eq!(
        engine
            .execute_query_contract(&reader, "get_customers", 2, &bad_null_for_non_nullable)
            .expect_err("null for non-nullable optional param")
            .code,
        ErrorCode::TypeError
    );

    let mut valid_v2 = Params::new();
    valid_v2.insert("min_age".to_string(), Value::Int(25));
    valid_v2.insert("null_note".to_string(), Value::Null);
    let ok_v2 = engine
        .execute_query_contract(&reader, "get_customers", 2, &valid_v2)
        .expect("valid v2");
    assert_eq!(ok_v2.stats.returned_rows, 2);
}

#[tokio::test]
async fn s06_l18_policy_intersection_effect_rejection_and_l21_no_partial_success() {
    let (engine, admin, reader) = setup_engine_with_customers().await;

    // Effect inference rejects Write statements in ReadOnly contracts.
    let write_in_ro = QueryContractDef {
        name: "bad_ro_write".to_string(),
        version: 1,
        language: QueryLanguage::VartaQl,
        body: r#"customers.where(age < 20).delete()"#.to_string(),
        params_schema: BTreeMap::new(),
        output_schema: BTreeMap::new(),
        strict_output: false,
        access: ContractAccess::ReadOnly,
        limits: PolicyLimits::default(),
    };
    let err = engine
        .register_query_contract(&admin, write_in_ro)
        .expect_err("read_only contract wrapping delete must fail");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // ReadWrite contract cannot be executed by a read-only principal (L18).
    let rw_contract = QueryContractDef {
        name: "purge_young".to_string(),
        version: 1,
        language: QueryLanguage::VartaQl,
        body: r#"customers.where(age < 20).delete()"#.to_string(),
        params_schema: BTreeMap::new(),
        output_schema: BTreeMap::new(),
        strict_output: false,
        access: ContractAccess::ReadWrite,
        limits: PolicyLimits::default(),
    };
    engine
        .register_query_contract(&admin, rw_contract)
        .expect("register rw");
    let err = engine
        .execute_query_contract(&reader, "purge_young", 1, &Params::new())
        .expect_err("reader cannot execute write contract");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // L18: Tenant policy caps max_rows = 1 while contract declares max_rows = 500.
    engine
        .assign_user_tenant_and_roles("reader", "tenant_tight", BTreeSet::new())
        .expect("assign tenant");
    engine
        .set_collection_tenant("customers", "tenant_tight")
        .expect("assign coll tenant");
    engine
        .set_tenant_query_policy(
            &admin,
            "tenant_tight",
            PolicyLimits {
                allow_write: false,
                allow_spill: false,
                max_rows: 1,
                max_scanned_rows: 100,
                timeout_ms: 5_000,
                max_memory_bytes: 1024 * 1024,
            },
        )
        .expect("set tenant policy");

    let wide_contract = QueryContractDef {
        name: "all_adults".to_string(),
        version: 1,
        language: QueryLanguage::VartaQl,
        body: "customers.where(age >= 25).select(name, age)".to_string(),
        params_schema: BTreeMap::new(),
        output_schema: BTreeMap::new(),
        strict_output: false,
        access: ContractAccess::ReadOnly,
        limits: PolicyLimits {
            allow_write: false,
            allow_spill: false,
            max_rows: 500,
            max_scanned_rows: 500,
            timeout_ms: 5_000,
            max_memory_bytes: 8 * 1024 * 1024,
        },
    };
    engine
        .register_query_contract(&admin, wide_contract)
        .expect("register wide");
    // 2 adults match, but tenant policy caps max_rows = 1 -> ResourceLimit, no partial rows (L21).
    let err = engine
        .execute_query_contract(&reader, "all_adults", 1, &Params::new())
        .expect_err("tenant cap must dominate contract max_rows");
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Relax tenant max_rows, test max_scanned_rows cap.
    engine
        .set_tenant_query_policy(
            &admin,
            "tenant_tight",
            PolicyLimits {
                allow_write: false,
                allow_spill: false,
                max_rows: 100,
                max_scanned_rows: 2,
                timeout_ms: 5_000,
                max_memory_bytes: 1024 * 1024,
            },
        )
        .expect("update tenant policy");
    let err = engine
        .execute_query_contract(&reader, "all_adults", 1, &Params::new())
        .expect_err("max_scanned_rows=2 must reject 4-row scan");
    assert_eq!(err.code, ErrorCode::ResourceLimit);

    // Output schema mismatch rejects entire result before returning partial rows (L21).
    engine
        .set_tenant_query_policy(&admin, "tenant_tight", PolicyLimits::default())
        .expect("relax tenant policy");
    let mut bad_out_schema = BTreeMap::new();
    bad_out_schema.insert(
        "name".to_string(),
        ContractFieldSpec::required(FieldType::String),
    );
    bad_out_schema.insert(
        "age".to_string(),
        ContractFieldSpec::required(FieldType::String),
    ); // Wrong type!
    engine
        .register_query_contract(
            &admin,
            QueryContractDef {
                name: "bad_output_shape".to_string(),
                version: 1,
                language: QueryLanguage::Sql,
                body: "SELECT name, age FROM customers WHERE age >= 25".to_string(),
                params_schema: BTreeMap::new(),
                output_schema: bad_out_schema,
                strict_output: true,
                access: ContractAccess::ReadOnly,
                limits: PolicyLimits::default(),
            },
        )
        .expect("register bad_output_shape");
    let err = engine
        .execute_query_contract(&reader, "bad_output_shape", 1, &Params::new())
        .expect_err("output shape mismatch must fail");
    assert_eq!(err.code, ErrorCode::ContractViolation);

    // Cooperative deadline = 0ms fails with DeadlineExceeded.
    engine
        .register_query_contract(
            &admin,
            QueryContractDef {
                name: "zero_deadline".to_string(),
                version: 1,
                language: QueryLanguage::Sql,
                body: "SELECT name, age FROM customers WHERE age >= 25".to_string(),
                params_schema: BTreeMap::new(),
                output_schema: BTreeMap::new(),
                strict_output: false,
                access: ContractAccess::ReadOnly,
                limits: PolicyLimits {
                    timeout_ms: 0,
                    ..PolicyLimits::default()
                },
            },
        )
        .expect("register zero_deadline");
    let err = engine
        .execute_query_contract(&reader, "zero_deadline", 1, &Params::new())
        .expect_err("0ms deadline must fail");
    assert_eq!(err.code, ErrorCode::DeadlineExceeded);
}

#[tokio::test]
async fn s06_catalog_change_invalidates_plan_and_sql_contract_works() {
    let (engine, admin, reader) = setup_engine_with_customers().await;

    let mut out_schema = BTreeMap::new();
    out_schema.insert(
        "name".to_string(),
        ContractFieldSpec::required(FieldType::String),
    );
    out_schema.insert(
        "age".to_string(),
        ContractFieldSpec::required(FieldType::Int),
    );

    engine
        .register_query_contract(
            &admin,
            QueryContractDef {
                name: "sql_adults".to_string(),
                version: 1,
                language: QueryLanguage::Sql,
                body: "SELECT name, age FROM customers WHERE age >= 30".to_string(),
                params_schema: BTreeMap::new(),
                output_schema: out_schema,
                strict_output: true,
                access: ContractAccess::ReadOnly,
                limits: PolicyLimits::default(),
            },
        )
        .expect("register sql contract");

    // First run compiles & caches plan.
    let r1 = engine
        .execute_query_contract(&reader, "sql_adults", 1, &Params::new())
        .expect("first run");
    assert!(r1.stats.plan_revalidated);
    assert_eq!(r1.stats.returned_rows, 1);

    // Second run without catalog changes reuses cached catalog version.
    let r2 = engine
        .execute_query_contract(&reader, "sql_adults", 1, &Params::new())
        .expect("second run");
    assert!(!r2.stats.plan_revalidated);

    // Creating an index mutates Catalog::version() and invalidates cached plan.
    let admin_sess = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: SecretString::new("AdminPass123!"),
        })
        .await
        .expect("auth admin");
    admin_sess
        .query("create index customers.age", Params::new())
        .await
        .expect("create index");

    let r3 = engine
        .execute_query_contract(&reader, "sql_adults", 1, &Params::new())
        .expect("third run after catalog change");
    assert!(r3.stats.plan_revalidated);
    assert!(r3.stats.catalog_version > r2.stats.catalog_version);
    assert_eq!(r3.stats.returned_rows, 1);
    // With index on age, only 1 row (age=35) is scanned instead of 4!
    assert_eq!(r3.stats.scanned_rows, 1);
}

#[tokio::test]
async fn vql09_vl26_020_strict_contract_violation_provisional_stream_and_encrypted_spill() {
    let spill_dir = std::env::temp_dir().join(format!(
        "varta_vql09_spill_{}",
        varta_types::RecordId::generate().as_str()
    ));
    std::fs::create_dir_all(&spill_dir).expect("create spill dir");

    let engine = Engine::open(EngineConfig {
        durability: DurabilityMode::Memory,
        exec_limits: ExecutionLimits {
            stream_chunk_size: 2,
            max_sort_memory_bytes: 64,
            max_memory_bytes: Some(1024 * 1024),
            spill_dir: Some(spill_dir.clone()),
            ..ExecutionLimits::default()
        },
        ..EngineConfig::default()
    })
    .await
    .expect("open engine");

    let admin_pw = SecretString::new("AdminPass123!");
    let admin = engine
        .bootstrap_owner("admin", &admin_pw)
        .expect("bootstrap");
    let reader_pw = SecretString::new("ReaderPass123!");
    let mut reader_perms = BTreeSet::new();
    reader_perms.insert(Permission::Read);
    let mut reader_grants = BTreeMap::new();
    reader_grants.insert("*".to_string(), reader_perms);
    engine
        .security()
        .create_user(&admin, "reader", &reader_pw, reader_grants, "admin")
        .expect("create reader");
    let reader_sess = engine
        .authenticate(Credentials {
            username: "reader".to_string(),
            password: reader_pw,
        })
        .await
        .expect("auth reader");
    let reader = reader_sess.principal().clone();

    let admin_sess = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: admin_pw,
        })
        .await
        .expect("auth admin");
    admin_sess
        .query("create collection events", Params::new())
        .await
        .expect("create collection");
    for (id, seq, tag) in [
        ("e1", Value::Int(1), "ok1"),
        ("e2", Value::Int(2), "ok2"),
        ("e3", Value::String("corrupt_type".to_string()), "bad3"),
        ("e4", Value::Int(4), "ok4"),
    ] {
        let mut p = Params::new();
        p.insert("s".to_string(), seq);
        admin_sess
            .query(
                &format!(r#"events.insert({{"_id": "{id}", "seq": $s, "tag": "{tag}"}})"#),
                p,
            )
            .await
            .expect("insert event");
    }

    // 1. Register strict sorted contract where row 3 (`e3`) violates `seq: int`
    //    when filtered to `_id <= "e4"`. Wait: sorting mixed types fails, so filter out `seq` comparison and sort by `_id`.
    let strict_vql = r#"
query list_events() -> List<{_id: string, seq: int}>:
    contract:
        access = read_only
        spill = true
        memory = 64MiB
    events.sort(_id asc).select(_id, seq)
"#;
    let strict_def = parse_vql_contract_def(strict_vql, 1).expect("parse vql");
    engine
        .register_query_contract(&admin, strict_def)
        .expect("register strict contract");

    // Complete mode (`strict`) buffers all chunks and fails with ContractViolation BEFORE publishing any rows (L21)
    let strict_err = engine
        .execute_query_contract(&reader, "list_events", 1, &Params::new())
        .expect_err("strict mode must fail on late chunk violation");
    assert_eq!(strict_err.code, ErrorCode::ContractViolation);
    assert!(engine
        .audit_chain_entries()
        .expect("audit")
        .iter()
        .any(|e| e.action == "contract_execute"
            && e.target.as_deref() == Some("list_events@v1")
            && e.outcome == "ContractViolation"));

    // Opt-in provisional streaming emits valid chunk 1 (2 rows: e1, e2), then emits TerminalError without Complete
    let stream_events =
        engine.execute_query_contract_provisional(&reader, "list_events", 1, &Params::new());
    assert!(matches!(
        &stream_events[0],
        ProvisionalStreamEvent::Chunk(rows) if rows.len() == 2
    ));
    assert!(matches!(
        stream_events.last(),
        Some(ProvisionalStreamEvent::TerminalError(err)) if err.code == ErrorCode::ContractViolation
    ));
    assert!(!stream_events
        .iter()
        .any(|ev| matches!(ev, ProvisionalStreamEvent::Complete { .. })));

    // 2. Encrypted spill permission gate & automatic spill file cleanup:
    //    Register clean collection exceeding `max_sort_memory_bytes: 64`.
    admin_sess
        .query("create collection clean_logs", Params::new())
        .await
        .expect("create clean_logs");
    for (id, score) in [("l1", 40), ("l2", 10), ("l3", 30), ("l4", 20)] {
        admin_sess
            .query(
                &format!(r#"clean_logs.insert({{"_id": "{id}", "score": {score}, "msg": "payload_data_{id}"}})"#),
                Params::new(),
            )
            .await
            .expect("insert clean");
    }

    // Default (`spill` omitted -> `allow_spill: false`) fails with ResourceLimit instead of spilling
    let no_spill_vql = r#"
query sorted_logs() -> List<{_id: string, score: int}>:
    contract:
        access = read_only
        memory = 16MiB
    clean_logs.sort(score asc).select(_id, score)
"#;
    let def_no_spill = parse_vql_contract_def(no_spill_vql, 1).expect("parse no spill");
    assert!(!def_no_spill.limits.allow_spill);
    engine
        .register_query_contract(&admin, def_no_spill)
        .expect("register v1");
    let no_spill_err = engine
        .execute_query_contract(&reader, "sorted_logs", 1, &Params::new())
        .expect_err("spill-disabled contract must fail when sort exceeds 64B");
    assert_eq!(no_spill_err.code, ErrorCode::ResourceLimit);

    // Explicitly enable `spill = true` on v2 -> spills cleanly using EncryptedSpillSorter & removes temp files
    let with_spill_vql = r#"
query sorted_logs() -> List<{_id: string, score: int}>:
    contract:
        access = read_only
        spill = true
        memory = 16MiB
    clean_logs.sort(score asc).select(_id, score)
"#;
    let def_with_spill = parse_vql_contract_def(with_spill_vql, 2).expect("parse spill");
    assert!(def_with_spill.limits.allow_spill);
    engine
        .register_query_contract(&admin, def_with_spill)
        .expect("register v2");
    let ok_spill = engine
        .execute_query_contract(&reader, "sorted_logs", 2, &Params::new())
        .expect("spill-enabled contract should succeed");
    assert_eq!(ok_spill.stats.returned_rows, 4);
    assert!(ok_spill.effective_policy.allow_spill);
    if let QueryOutput::Rows { chunks, .. } = ok_spill.output {
        let scores: Vec<_> = chunks
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("score").cloned())
            .collect();
        assert_eq!(
            scores,
            vec![
                Value::Int(10),
                Value::Int(20),
                Value::Int(30),
                Value::Int(40)
            ]
        );
    }
    let leftover = std::fs::read_dir(&spill_dir)
        .expect("read spill dir")
        .count();
    assert_eq!(
        leftover, 0,
        "spill directory must be clean after completion"
    );

    // Tenant policy intersection (`L18`) overriding `allow_spill: false` blocks spill even on v2
    engine
        .assign_user_tenant_and_roles("reader", "tenant_no_spill", BTreeSet::new())
        .expect("assign tenant");
    engine
        .set_collection_tenant("clean_logs", "tenant_no_spill")
        .expect("set coll tenant");
    engine
        .set_tenant_query_policy(
            &admin,
            "tenant_no_spill",
            PolicyLimits {
                allow_spill: false,
                ..PolicyLimits::default()
            },
        )
        .expect("set tenant policy");
    let blocked_by_tenant = engine
        .execute_query_contract(&reader, "sorted_logs", 2, &Params::new())
        .expect_err("tenant allow_spill=false must override contract spill=true");
    assert_eq!(blocked_by_tenant.code, ErrorCode::ResourceLimit);

    let _ = std::fs::remove_dir_all(&spill_dir);
}
