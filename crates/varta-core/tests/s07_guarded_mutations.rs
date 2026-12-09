#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use varta_core::{
    parse_vql_guarded_mutation, DurabilityMode, Engine, EngineConfig, GuardedMutationDef,
    MutationGuard, QueryLanguage,
};
use varta_query::Params;
use varta_security::{Credentials, MaskRule, Permission, Principal, RowFieldPolicy, SecretString};
use varta_types::{ErrorCode, Value};

async fn setup_guarded_engine() -> (Engine, Principal, Principal, Principal) {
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

    let writer_pw = SecretString::new("WriterPass123!");
    let mut writer_perms = BTreeSet::new();
    writer_perms.insert(Permission::Read);
    writer_perms.insert(Permission::Write);
    let mut writer_grants = BTreeMap::new();
    writer_grants.insert("*".to_string(), writer_perms);
    engine
        .security()
        .create_user(&admin, "writer", &writer_pw, writer_grants, "admin")
        .expect("create writer");
    let writer = engine
        .authenticate(Credentials {
            username: "writer".to_string(),
            password: writer_pw,
        })
        .await
        .expect("auth writer")
        .principal()
        .clone();

    let other_pw = SecretString::new("OtherPass123!");
    let mut other_perms = BTreeSet::new();
    other_perms.insert(Permission::Read);
    other_perms.insert(Permission::Write);
    let mut other_grants = BTreeMap::new();
    other_grants.insert("*".to_string(), other_perms);
    engine
        .security()
        .create_user(
            &admin,
            "other_tenant_user",
            &other_pw,
            other_grants,
            "admin",
        )
        .expect("create other");
    let other = engine
        .authenticate(Credentials {
            username: "other_tenant_user".to_string(),
            password: other_pw,
        })
        .await
        .expect("auth other")
        .principal()
        .clone();

    engine
        .assign_user_tenant_and_roles("writer", "tenant_a", BTreeSet::new())
        .expect("assign writer tenant");
    engine
        .assign_user_tenant_and_roles("admin", "tenant_a", BTreeSet::new())
        .expect("assign admin tenant");
    engine
        .assign_user_tenant_and_roles("other_tenant_user", "tenant_b", BTreeSet::new())
        .expect("assign other tenant");
    engine
        .set_collection_tenant("customers", "tenant_a")
        .expect("assign collection tenant");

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
    for (id, name, age, email) in [
        ("c1", "Ayu", 19, "ayu@example.com"),
        ("c2", "Budi", 22, "budi@example.com"),
        ("c3", "Citra", 35, "citra@example.com"),
    ] {
        admin_sess
            .query(
                &format!(
                    r#"customers.insert({{"_id": "{id}", "name": "{name}", "age": {age}, "status": "active", "secret_email": "{email}"}})"#
                ),
                Params::new(),
            )
            .await
            .expect("insert");
    }

    // Mask secret_email for non-owners so preview diffs are redacted.
    let mut policy = RowFieldPolicy::default();
    policy.field_masks.insert(
        "secret_email".to_string(),
        (BTreeSet::new(), MaskRule::Redact),
    );
    engine
        .set_row_field_policy("customers", policy)
        .expect("set policy");

    (engine, admin, writer, other)
}

#[tokio::test]
async fn s07_guarded_mutation_preview_redaction_approval_idempotency_and_replay() {
    let (engine, admin, writer, _other) = setup_guarded_engine().await;

    let src = r#"
change deactivate_young:
    target:
        customers.where(age < 25)
    action:
        update(status = "inactive")
    guard:
        max_affected = 10
        require_preview = true
        require_approval = true
        separation_of_duties = true
        preview_ttl_ms = 60000
"#;
    let def = parse_vql_guarded_mutation(src, 1).expect("parse change");

    // Non-admin cannot register intent.
    let err = engine
        .register_guarded_mutation(&writer, def.clone())
        .expect_err("writer cannot register");
    assert_eq!(err.code, ErrorCode::Forbidden);

    engine
        .register_guarded_mutation(&admin, def)
        .expect("admin register");

    // Preview does not mutate, returns redacted diff and 2 targets.
    let preview = engine
        .preview_guarded_mutation(&writer, "deactivate_young", 1, &Params::new(), 1_000)
        .expect("preview");
    assert_eq!(preview.affected_count, 2);
    assert!(preview.requires_approval);
    assert_eq!(preview.sample_diffs.len(), 2);
    assert_eq!(
        preview.sample_diffs[0].redacted_doc.get("secret_email"),
        Some(&Value::String("[REDACTED]".to_string()))
    );

    // Executing before approval fails.
    let err = engine
        .execute_guarded_mutation(
            &writer,
            &preview.preview_id,
            &Params::new(),
            Some("k1"),
            1_100,
        )
        .expect_err("must require approval");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // Separation of duties: preview creator cannot self-approve.
    let err = engine
        .approve_guarded_mutation(&writer, &preview.preview_id, 1_200)
        .expect_err("self-approval must fail");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // Distinct approver approves.
    engine
        .approve_guarded_mutation(&admin, &preview.preview_id, 1_300)
        .expect("admin approve");

    // Execute with idempotency key.
    let outcome = engine
        .execute_guarded_mutation(
            &writer,
            &preview.preview_id,
            &Params::new(),
            Some("idem-1"),
            1_400,
        )
        .expect("execute");
    assert_eq!(outcome.affected, 2);
    assert!(!outcome.replayed_idempotency);

    // Idempotent retry with same key returns stored outcome without re-running.
    let retry = engine
        .execute_guarded_mutation(
            &writer,
            &preview.preview_id,
            &Params::new(),
            Some("idem-1"),
            1_500,
        )
        .expect("idempotent retry");
    assert!(retry.replayed_idempotency);
    assert_eq!(retry.commit_seq, outcome.commit_seq);

    // L20: Replay with a different key or no key is denied.
    let replay_err = engine
        .execute_guarded_mutation(
            &writer,
            &preview.preview_id,
            &Params::new(),
            Some("idem-other"),
            1_600,
        )
        .expect_err("replay must be denied");
    assert_eq!(replay_err.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn s07_l19_stale_preview_on_concurrent_matching_insert() {
    let (engine, admin, writer, _other) = setup_guarded_engine().await;

    engine
        .register_guarded_mutation(
            &admin,
            GuardedMutationDef {
                name: "deactivate_young".to_string(),
                version: 1,
                language: QueryLanguage::VartaQl,
                body: r#"customers.where(age < 25).update({"status": "inactive"})"#.to_string(),
                guard: MutationGuard::default(),
            },
        )
        .expect("register");

    let preview = engine
        .preview_guarded_mutation(&writer, "deactivate_young", 1, &Params::new(), 1_000)
        .expect("preview");
    assert_eq!(preview.affected_count, 2);

    engine
        .approve_guarded_mutation(&admin, &preview.preview_id, 1_100)
        .expect("approve");

    // Concurrent matching insert bumps collection mutation epoch!
    let admin_sess = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: SecretString::new("AdminPass123!"),
        })
        .await
        .expect("auth admin");
    admin_sess
        .query(
            r#"customers.insert({"_id": "c4", "name": "Dina", "age": 20, "status": "active", "secret_email": "dina@example.com"})"#,
            Params::new(),
        )
        .await
        .expect("concurrent insert");

    // L19: Execution must reject stale preview with zero writes!
    let err = engine
        .execute_guarded_mutation(&writer, &preview.preview_id, &Params::new(), None, 1_200)
        .expect_err("stale preview must fail");
    assert_eq!(err.code, ErrorCode::Conflict);

    // Verify c1 is still active (no writes occurred).
    let check = admin_sess
        .query(
            r#"customers.where(_id == "c1").select(status)"#,
            Params::new(),
        )
        .await
        .expect("check c1");
    if let varta_query::QueryOutput::Rows { chunks, .. } = check {
        assert_eq!(
            chunks[0][0].get("status"),
            Some(&Value::String("active".to_string()))
        );
    } else {
        unreachable!("expected rows");
    }
}

#[tokio::test]
async fn s07_l20_expiry_cross_tenant_and_raw_sql_vql_bypass_denied() {
    let (engine, admin, writer, other) = setup_guarded_engine().await;

    engine
        .register_guarded_mutation(
            &admin,
            GuardedMutationDef {
                name: "purge_young".to_string(),
                version: 1,
                language: QueryLanguage::Sql,
                body: "DELETE FROM customers WHERE age < 25".to_string(),
                guard: MutationGuard {
                    preview_ttl_ms: 1_000,
                    ..MutationGuard::default()
                },
            },
        )
        .expect("register sql guarded mutation");

    let preview = engine
        .preview_guarded_mutation(&writer, "purge_young", 1, &Params::new(), 10_000)
        .expect("preview");

    // L20: Cross-tenant approval denied.
    let err = engine
        .approve_guarded_mutation(&other, &preview.preview_id, 10_100)
        .expect_err("cross-tenant approval denied");
    assert_eq!(err.code, ErrorCode::Forbidden);

    // L20: Expired preview denied on approval and execution.
    let err = engine
        .approve_guarded_mutation(&admin, &preview.preview_id, 12_000)
        .expect_err("expired preview approval denied");
    assert_eq!(err.code, ErrorCode::DeadlineExceeded);

    // Approve in time, then expire before execution -> denied.
    engine
        .approve_guarded_mutation(&admin, &preview.preview_id, 10_500)
        .expect("approve within ttl");
    let err = engine
        .execute_guarded_mutation(&writer, &preview.preview_id, &Params::new(), None, 12_000)
        .expect_err("expired preview execution denied");
    assert_eq!(err.code, ErrorCode::DeadlineExceeded);

    // L20: Protect collection against raw VartaQL/SQL mutation bypass.
    engine
        .set_guarded_mutation_required(&admin, "customers", true)
        .expect("enable guarded requirement");

    let admin_sess = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: SecretString::new("AdminPass123!"),
        })
        .await
        .expect("auth admin");

    // Raw VartaQL update/delete denied.
    let vql_err = admin_sess
        .query(r#"customers.where(age < 25).delete()"#, Params::new())
        .await
        .expect_err("raw VQL delete must be denied");
    assert_eq!(vql_err.code, ErrorCode::Forbidden);

    // Raw SQL UPDATE/DELETE denied.
    let sql_del_err = admin_sess
        .query_with_language(
            "DELETE FROM customers WHERE age < 25",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("raw SQL delete must be denied");
    assert_eq!(sql_del_err.code, ErrorCode::Forbidden);

    let sql_upd_err = admin_sess
        .query_with_language(
            "UPDATE customers SET status = 'inactive' WHERE age < 25",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .expect_err("raw SQL update must be denied");
    assert_eq!(sql_upd_err.code, ErrorCode::Forbidden);

    // Guarded workflow still succeeds on protected collection!
    let fresh_prv = engine
        .preview_guarded_mutation(&writer, "purge_young", 1, &Params::new(), 20_000)
        .expect("fresh preview");
    engine
        .approve_guarded_mutation(&admin, &fresh_prv.preview_id, 20_100)
        .expect("approve fresh");
    let ok = engine
        .execute_guarded_mutation(&writer, &fresh_prv.preview_id, &Params::new(), None, 20_200)
        .expect("guarded execute on protected collection");
    assert_eq!(ok.affected, 2);
}
