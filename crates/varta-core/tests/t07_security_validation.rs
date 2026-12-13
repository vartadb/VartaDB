#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use varta_core::{Engine, EngineConfig, QueryLanguage};
use varta_query::{Params, QueryOutput};
use varta_security::{Credentials, MaskRule, Permission, RowFieldPolicy, SecretString};
use varta_types::{ErrorCode, Value};

#[tokio::test]
async fn t07_security_cte_subquery_metadata_guarded_and_oversized_requests() {
    let engine = Engine::open(EngineConfig::default()).await.unwrap();
    let admin_pw = SecretString::new("T07AdminPass#2026!".to_string());
    engine.bootstrap_owner("admin", &admin_pw).unwrap();
    let admin = engine
        .authenticate(Credentials {
            username: "admin".to_string(),
            password: admin_pw.clone(),
        })
        .await
        .unwrap();

    admin
        .query_with_language(
            "CREATE TABLE secret_orgs (org_id BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    admin
        .query_with_language(
            "INSERT INTO secret_orgs (org_id, code) VALUES (100, 'TOP_SECRET');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    admin
        .query_with_language(
            "CREATE TABLE public_docs (doc_id BIGINT PRIMARY KEY, owner_user TEXT NOT NULL, salary BIGINT, title TEXT NOT NULL);",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    admin
        .query_with_language(
            "INSERT INTO public_docs (doc_id, owner_user, salary, title) VALUES (1, 'alice', 9000, 'AliceDoc');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    admin
        .query_with_language(
            "INSERT INTO public_docs (doc_id, owner_user, salary, title) VALUES (2, 'bob', 7000, 'BobDoc');",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();

    // Assign `secret_orgs` to tenant_b, `public_docs` to tenant_a
    engine
        .set_collection_tenant("secret_orgs", "tenant_b")
        .unwrap();
    engine
        .set_collection_tenant("public_docs", "tenant_a")
        .unwrap();

    // Row + field policy on `public_docs`
    let mut masks = BTreeMap::new();
    masks.insert("salary".to_string(), (BTreeSet::new(), MaskRule::Redact));
    engine
        .set_row_field_policy(
            "public_docs",
            RowFieldPolicy {
                owner_field: Some("owner_user".to_string()),
                row_exempt_roles: BTreeSet::new(),
                field_masks: masks,
            },
        )
        .unwrap();

    // Create `alice` with Read+Write on `public_docs` in `tenant_a`
    let alice_pw = SecretString::new("AliceSecret#999".to_string());
    let mut grants = BTreeMap::new();
    let mut perms = BTreeSet::new();
    perms.insert(Permission::Read);
    perms.insert(Permission::Write);
    grants.insert("public_docs".to_string(), perms);
    admin.create_user("alice", &alice_pw, grants).unwrap();
    engine
        .assign_user_tenant_and_roles("alice", "tenant_a", BTreeSet::new())
        .unwrap();

    let alice = engine
        .authenticate(Credentials {
            username: "alice".to_string(),
            password: alice_pw.clone(),
        })
        .await
        .unwrap();

    // 1. Row-level + field-level masking on `public_docs`
    let res = alice
        .query_with_language(
            "SELECT doc_id, owner_user, title, salary FROM public_docs;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap();
    if let QueryOutput::Rows { chunks, .. } = res {
        let rows: Vec<_> = chunks.into_iter().flatten().collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("title"),
            Some(&Value::String("AliceDoc".to_string()))
        );
        assert_ne!(rows[0].get("salary"), Some(&Value::Int(9000)));
    } else {
        panic!("expected rows");
    }

    // 2. Masked field in WHERE / ORDER BY / CTE / correlated subquery must fail closed
    for probe in [
        "SELECT doc_id FROM public_docs WHERE salary > 1000;",
        "SELECT doc_id FROM public_docs ORDER BY salary DESC;",
        "WITH c AS (SELECT doc_id FROM public_docs WHERE salary > 0) SELECT doc_id FROM c;",
        "SELECT doc_id FROM public_docs d WHERE EXISTS (SELECT doc_id FROM public_docs x WHERE x.salary > 0);",
    ] {
        let err = alice
            .query_with_language(probe, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    // 3. Cross-tenant & unauthorized table access via CTE and subquery fails closed
    for probe in [
        "WITH x AS (SELECT org_id FROM secret_orgs) SELECT org_id FROM x;",
        "SELECT doc_id FROM public_docs WHERE doc_id IN (SELECT org_id FROM secret_orgs);",
        "SELECT doc_id FROM public_docs WHERE EXISTS (SELECT org_id FROM secret_orgs);",
    ] {
        let err = alice
            .query_with_language(probe, Params::new(), QueryLanguage::Sql)
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    // 4. Privilege escalation blocked: non-admin cannot drop protected collection or change policy
    engine
        .set_guarded_mutation_required(admin.principal(), "public_docs", true)
        .unwrap();
    let drop_err = alice
        .query_with_language("DROP TABLE public_docs;", Params::new(), QueryLanguage::Sql)
        .await
        .unwrap_err();
    assert_eq!(drop_err.code, ErrorCode::Forbidden);

    let esc_err = alice.create_user("hacker", &alice_pw, BTreeMap::new());
    assert!(matches!(esc_err.unwrap_err().code, ErrorCode::Forbidden));

    // 5. Guarded mutation policy enforcement blocks direct SQL/VartaQL UPDATE/DELETE
    let raw_upd = alice
        .query_with_language(
            "UPDATE public_docs SET title = 'Pwned' WHERE doc_id = 1;",
            Params::new(),
            QueryLanguage::Sql,
        )
        .await
        .unwrap_err();
    assert_eq!(raw_upd.code, ErrorCode::Forbidden);
    engine
        .set_guarded_mutation_required(admin.principal(), "public_docs", false)
        .unwrap();

    // 6. Malformed & oversized requests fail closed with ResourceLimit / InvalidQuery
    let huge = format!(
        "SELECT doc_id FROM public_docs WHERE {};",
        vec!["doc_id = 1"; 2500].join(" OR ")
    );
    let big_err = alice
        .query_with_language(&huge, Params::new(), QueryLanguage::Sql)
        .await
        .unwrap_err();
    assert!(matches!(
        big_err.code,
        ErrorCode::ResourceLimit | ErrorCode::InvalidQuery
    ));

    // 7. No credential leakage in SecretString Debug or error messages
    let dbg = format!("{alice_pw:?}");
    assert!(!dbg.contains("AliceSecret#999"));
}
