//! VQL11 Protected Data Policy freeze (`LS06`, `LS13`, `L11`, `VL26-021`, `VL26-022`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use varta_core::{Engine, EngineConfig, QueryLanguage, Session};
use varta_query::Params;
use varta_security::{Credentials, MaskRule, Permission, RowFieldPolicy, SecretString};
use varta_types::{ErrorCode, VartaError};

async fn login(engine: &Engine, user: &str, pass: &str) -> Session {
    engine
        .authenticate(Credentials {
            username: user.to_string(),
            password: SecretString::new(pass.to_string()),
        })
        .await
        .unwrap()
}

async fn setup() -> (Engine, Session, Session) {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let owner_pw = SecretString::new("owner-vql11-pass".to_string());
    let owner = engine.bootstrap_owner("owner", &owner_pw).unwrap();
    let owner_sess = login(&engine, "owner", "owner-vql11-pass").await;

    owner_sess
        .query("create collection staff", Params::new())
        .await
        .unwrap();
    owner_sess
        .query("create collection other_tenant", Params::new())
        .await
        .unwrap();
    for q in [
        r#"staff.insert({"_id": "s1", "name": "Ayu", "salary": 100, "ssn": {"num": "111"}})"#,
        r#"staff.insert({"_id": "s2", "name": "Budi", "salary": 200})"#,
        r#"other_tenant.insert({"_id": "t1", "v": 1})"#,
    ] {
        owner_sess.query(q, Params::new()).await.unwrap();
    }

    // Analyst: read + write + DDL on all collections, but not admin, no exempt role.
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    perms.insert(Permission::Write);
    perms.insert(Permission::Ddl);
    let mut grants = BTreeMap::new();
    grants.insert("*".to_string(), perms);
    engine
        .security()
        .create_user(
            &owner,
            "analyst",
            &SecretString::new("analyst-pass".to_string()),
            grants,
            "owner",
        )
        .unwrap();
    engine
        .assign_user_tenant_and_roles("analyst", "default", BTreeSet::new())
        .unwrap();
    engine
        .set_collection_tenant("other_tenant", "tenant_x")
        .unwrap();

    let mut masks = BTreeMap::new();
    masks.insert(
        "salary".to_string(),
        (BTreeSet::from(["hr".to_string()]), MaskRule::Redact),
    );
    masks.insert(
        "ssn".to_string(),
        (BTreeSet::from(["hr".to_string()]), MaskRule::Redact),
    );
    engine
        .set_row_field_policy_as(
            &owner,
            "staff",
            RowFieldPolicy {
                owner_field: None,
                row_exempt_roles: BTreeSet::new(),
                field_masks: masks,
            },
        )
        .unwrap();

    let analyst = login(&engine, "analyst", "analyst-pass").await;
    (engine, owner_sess, analyst)
}

fn assert_opaque(err: &VartaError) {
    assert_eq!(err.code, ErrorCode::Forbidden, "{err:?}");
    assert_eq!(err.message, "access denied");
    for leak in ["salary", "ssn", "staff", "other_tenant", "tenant_x", "num"] {
        assert!(!err.message.contains(leak), "leaked '{leak}' in {err:?}");
    }
}

#[tokio::test]
async fn vql11_vl26_021_hidden_fields_fail_closed_with_opaque_diagnostic() {
    let (engine, _owner, analyst) = setup().await;

    // Plain projection of a masked field is allowed but masked (never omitted / Missing).
    let out = analyst
        .query(
            r#"staff.where(_id == "s1").select(name, salary)"#,
            Params::new(),
        )
        .await
        .unwrap();
    if let varta_query::QueryOutput::Rows { chunks, .. } = out {
        let row = &chunks[0][0];
        assert_eq!(
            row.get("salary"),
            Some(&varta_types::Value::String("[REDACTED]".to_string()))
        );
    } else {
        panic!("expected rows");
    }

    // Every non-output reference to a hidden field aborts before evaluation, identically.
    let denied_vql = [
        "staff.where(salary > 150)",
        "staff.where(is_missing(salary))",
        "staff.where(is_null(salary))",
        "staff.sort(salary desc)",
        r#"staff.where(ssn.num == "111")"#,
        "staff.group(salary).aggregate(n = count())",
        "staff.aggregate(total = sum(salary))",
        "staff.select(pay = salary)",
        "staff.select(n = ssn.num)",
        "explain staff.where(salary > 1)",
    ];
    for q in denied_vql {
        let err = analyst.query(q, Params::new()).await.unwrap_err();
        assert_opaque(&err);
    }

    // SQL route enforces the identical policy and diagnostic.
    for q in [
        "SELECT name FROM staff WHERE salary > 150;",
        "SELECT name FROM staff ORDER BY salary DESC;",
        "SELECT salary AS pay FROM staff;",
        "UPDATE staff SET name = 'x' WHERE salary > 1;",
        "DELETE FROM staff WHERE salary > 1;",
    ] {
        let err = analyst
            .query_with_language(q, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_opaque(&err);
    }

    // Explicit transactions take the same choke point.
    let mut tx = analyst.begin().await.unwrap();
    let err = tx
        .query("staff.where(salary > 1)", Params::new())
        .await
        .unwrap_err();
    assert_opaque(&err);

    // Restricted audit records the exact hidden field; public error never does.
    let audit = engine.audit_chain_entries().unwrap();
    assert!(audit.iter().any(|e| e.action == "predicate_policy"
        && e.decision == "deny"
        && e.outcome == "forbidden:hidden_field=salary"));
    assert!(audit
        .iter()
        .any(|e| e.outcome == "forbidden:hidden_field=ssn.num"));
}

#[tokio::test]
async fn vql11_vl26_022_tenant_isolation_and_admin_owned_protected_policy() {
    let (engine, owner, analyst) = setup().await;

    // Cross-tenant access is opaque on VartaQL, SQL, and joins.
    assert_opaque(
        &analyst
            .query("other_tenant.where(v == 1)", Params::new())
            .await
            .unwrap_err(),
    );
    assert_opaque(
        &analyst
            .query_with_language(
                "SELECT v FROM other_tenant;",
                Params::new(),
                QueryLanguage::Sql,
            )
            .await
            .unwrap_err(),
    );
    assert_opaque(
        &analyst
            .query(
                "staff.join(other_tenant as o, on = staff._id == o._id)",
                Params::new(),
            )
            .await
            .unwrap_err(),
    );

    // Non-admin cannot define or weaken protected policy.
    let analyst_principal = analyst.principal().clone();
    assert_opaque(
        &engine
            .set_row_field_policy_as(&analyst_principal, "staff", RowFieldPolicy::default())
            .unwrap_err(),
    );
    assert_eq!(
        engine
            .set_guarded_mutation_required(&analyst_principal, "staff", false)
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );

    // Non-admin with DDL permission cannot drop a protected collection (VartaQL or SQL).
    assert!(engine.is_protected_collection("staff").unwrap());
    assert_opaque(
        &analyst
            .query("drop collection staff", Params::new())
            .await
            .unwrap_err(),
    );
    assert_opaque(
        &analyst
            .query_with_language("DROP TABLE staff;", Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err(),
    );
    // Policy is still intact after denied drops.
    assert_opaque(
        &analyst
            .query("staff.where(salary > 1)", Params::new())
            .await
            .unwrap_err(),
    );

    // Unprotected collection drop by DDL-capable non-admin is unaffected.
    owner
        .query("create collection scratch", Params::new())
        .await
        .unwrap();
    assert!(!engine.is_protected_collection("scratch").unwrap());
    analyst
        .query("drop collection scratch", Params::new())
        .await
        .unwrap();

    // Admin drop of a protected collection succeeds with a separate audit entry.
    owner
        .query("drop collection staff", Params::new())
        .await
        .unwrap();
    let audit = engine.audit_chain_entries().unwrap();
    assert!(audit
        .iter()
        .any(|e| e.action == "protected_drop" && e.decision == "deny"));
    assert!(audit.iter().any(|e| e.action == "protected_drop"
        && e.decision == "allow"
        && e.outcome == "admin_drop_with_protected_policy"));
    assert!(audit.iter().any(|e| e.action == "protected_policy_set"
        && e.decision == "deny"
        && e.outcome == "forbidden:not_admin"));
}

#[tokio::test]
async fn vql14_vl26_022_mid_session_privilege_revocation() {
    let (engine, _owner_sess, analyst) = setup().await;
    let owner_principal = engine
        .security()
        .authenticate(
            &Credentials {
                username: "owner".to_string(),
                password: SecretString::new("owner-vql11-pass".to_string()),
            },
            "req-owner-auth",
        )
        .unwrap()
        .0;

    // 1. Initially analyst can read and write `staff` on both Session and open SessionTransaction.
    analyst
        .query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
        .await
        .unwrap();
    let mut tx = analyst.begin().await.unwrap();
    tx.query(
        r#"staff.where(_id == "s2").update({"name": "Budi2"})"#,
        Params::new(),
    )
    .await
    .unwrap();

    // 2. Admin revokes Write/Ddl grants mid-session (leaving only Read).
    let mut read_only = BTreeMap::new();
    read_only.insert("*".to_string(), BTreeSet::from([Permission::Read]));
    engine
        .security()
        .update_user_grants(&owner_principal, "analyst", read_only, "req-revoke-write")
        .unwrap();

    // Existing Session and open SessionTransaction immediately reject writes with Forbidden.
    let sess_write_err = analyst
        .query(
            r#"staff.where(_id == "s1").update({"name": "Nope"})"#,
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(sess_write_err.code, ErrorCode::Forbidden);

    let tx_write_err = tx
        .query(
            r#"staff.where(_id == "s1").update({"name": "Nope"})"#,
            Params::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(tx_write_err.code, ErrorCode::Forbidden);

    // Reads still succeed while Read grant remains.
    analyst
        .query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
        .await
        .unwrap();
    tx.query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
        .await
        .unwrap();

    // 3. Admin revokes all grants mid-session -> reads also fail closed immediately.
    engine
        .security()
        .update_user_grants(
            &owner_principal,
            "analyst",
            BTreeMap::new(),
            "req-revoke-all",
        )
        .unwrap();
    assert_eq!(
        analyst
            .query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    assert_eq!(
        tx.query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Forbidden
    );
    tx.rollback();

    // 4. Logout / token revocation fails closed with Unauthenticated.
    analyst.logout().unwrap();
    let unauth = analyst
        .query(r#"staff.where(_id == "s1").select(name)"#, Params::new())
        .await
        .unwrap_err();
    assert_eq!(unauth.code, ErrorCode::Unauthenticated);
}
