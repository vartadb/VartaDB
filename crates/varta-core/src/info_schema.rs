//! Scoped `INFORMATION_SCHEMA` metadata views with principal-aware RBAC,
//! tenant isolation, and row/field policy filtering (`SQLC05`, `OD-24`).

use std::collections::BTreeMap;

use varta_catalog::FieldConstraint;
use varta_query::PhysicalPlan;
use varta_security::{Permission, Principal};
use varta_types::{Result, Value};

use crate::Engine;

/// Returns `true` if `plan` contains any [`PhysicalPlan::InfoSchemaScan`] node.
pub(crate) fn plan_uses_info_schema(plan: &PhysicalPlan) -> bool {
    match plan {
        PhysicalPlan::InfoSchemaScan { .. } => true,
        PhysicalPlan::Explain(inner) | PhysicalPlan::GroupAggregate { input: inner, .. } => {
            plan_uses_info_schema(inner)
        }
        PhysicalPlan::Pipeline { input, .. } => plan_uses_info_schema(input),
        PhysicalPlan::HashJoin { left, right, .. }
        | PhysicalPlan::Union { left, right }
        | PhysicalPlan::SetOp { left, right, .. } => {
            plan_uses_info_schema(left) || plan_uses_info_schema(right)
        }
        PhysicalPlan::WithCtes { ctes, body } => {
            ctes.iter().any(|(_, p)| plan_uses_info_schema(p)) || plan_uses_info_schema(body)
        }
        PhysicalPlan::WithSubqueries { subqueries, inner } => {
            subqueries.iter().any(|(p, _)| plan_uses_info_schema(p)) || plan_uses_info_schema(inner)
        }
        _ => false,
    }
}

/// Builds the principal-filtered and tenant-isolated `INFORMATION_SCHEMA` views.
pub(crate) fn build_info_schema_map(
    engine: &Engine,
    principal: &Principal,
) -> Result<BTreeMap<String, Vec<BTreeMap<String, Value>>>> {
    let cat = engine.catalog_snapshot()?;
    let (_, actor_roles) = engine.user_tenant_and_roles(principal)?;
    let is_global_admin = principal.has_permission(Permission::Admin, "*");

    let mut schemata_rows = Vec::new();
    for schema_name in ["public", "information_schema"] {
        let mut r = BTreeMap::new();
        r.insert(
            "catalog_name".to_string(),
            Value::String("vartadb".to_string()),
        );
        r.insert(
            "schema_name".to_string(),
            Value::String(schema_name.to_string()),
        );
        r.insert(
            "schema_owner".to_string(),
            Value::String("admin".to_string()),
        );
        schemata_rows.push(r);
    }

    let mut tables_rows = Vec::new();
    let mut columns_rows = Vec::new();
    let mut table_constraints_rows = Vec::new();
    let mut key_column_usage_rows = Vec::new();
    let mut referential_constraints_rows = Vec::new();
    let mut table_privileges_rows = Vec::new();

    for coll_name in cat.list_collections() {
        let coll = cat.get_collection(coll_name)?;
        // Principal-aware RBAC + tenant isolation (`OD-24`, `OD-27`).
        let can_read = is_global_admin || principal.has_permission(Permission::Read, &coll.name);
        if !can_read {
            continue;
        }
        let (coll_tenant, _) = (engine.collection_tenant(&coll.name)?, ());
        let (actor_tenant, _) = engine.user_tenant_and_roles(principal)?;
        if !is_global_admin && coll_tenant != actor_tenant {
            continue;
        }

        // Row/field policy masked/hidden fields must not be disclosed to non-exempt principals.
        let hidden_fields: std::collections::BTreeSet<String> = if is_global_admin {
            std::collections::BTreeSet::new()
        } else {
            let pol_opt = engine
                .inner
                .row_policies
                .lock()
                .ok()
                .and_then(|g| g.get(&coll.name).cloned());
            match pol_opt {
                Some(pol) => pol
                    .field_masks
                    .keys()
                    .filter(|f| pol.authorize_predicate_field(f, &actor_roles).is_err())
                    .cloned()
                    .collect(),
                None => std::collections::BTreeSet::new(),
            }
        };

        // TABLES row
        let mut tbl = BTreeMap::new();
        tbl.insert(
            "table_catalog".to_string(),
            Value::String("vartadb".to_string()),
        );
        tbl.insert(
            "table_schema".to_string(),
            Value::String("public".to_string()),
        );
        tbl.insert("table_name".to_string(), Value::String(coll.name.clone()));
        tbl.insert(
            "table_type".to_string(),
            Value::String("BASE TABLE".to_string()),
        );
        tables_rows.push(tbl);

        // Always expose `_id` primary key column + constraint.
        let mut id_col = BTreeMap::new();
        id_col.insert(
            "table_catalog".to_string(),
            Value::String("vartadb".to_string()),
        );
        id_col.insert(
            "table_schema".to_string(),
            Value::String("public".to_string()),
        );
        id_col.insert("table_name".to_string(), Value::String(coll.name.clone()));
        id_col.insert("column_name".to_string(), Value::String("_id".to_string()));
        id_col.insert("ordinal_position".to_string(), Value::Int(1));
        id_col.insert("is_nullable".to_string(), Value::String("NO".to_string()));
        id_col.insert("data_type".to_string(), Value::String("TEXT".to_string()));
        columns_rows.push(id_col);

        let pk_name = format!("pk_{}", coll.name);
        let mut pk_tc = BTreeMap::new();
        pk_tc.insert(
            "constraint_catalog".to_string(),
            Value::String("vartadb".to_string()),
        );
        pk_tc.insert(
            "constraint_schema".to_string(),
            Value::String("public".to_string()),
        );
        pk_tc.insert(
            "constraint_name".to_string(),
            Value::String(pk_name.clone()),
        );
        pk_tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
        pk_tc.insert(
            "constraint_type".to_string(),
            Value::String("PRIMARY KEY".to_string()),
        );
        table_constraints_rows.push(pk_tc);

        let mut pk_kcu = BTreeMap::new();
        pk_kcu.insert("constraint_name".to_string(), Value::String(pk_name));
        pk_kcu.insert("table_name".to_string(), Value::String(coll.name.clone()));
        pk_kcu.insert("column_name".to_string(), Value::String("_id".to_string()));
        pk_kcu.insert("ordinal_position".to_string(), Value::Int(1));
        key_column_usage_rows.push(pk_kcu);

        if let Some(ref schema) = coll.schema {
            let mut ordinal = 2i64;
            for (field_name, def) in &schema.fields {
                if hidden_fields.contains(field_name) {
                    continue;
                }
                let mut col_row = BTreeMap::new();
                col_row.insert(
                    "table_catalog".to_string(),
                    Value::String("vartadb".to_string()),
                );
                col_row.insert(
                    "table_schema".to_string(),
                    Value::String("public".to_string()),
                );
                col_row.insert("table_name".to_string(), Value::String(coll.name.clone()));
                col_row.insert("column_name".to_string(), Value::String(field_name.clone()));
                col_row.insert("ordinal_position".to_string(), Value::Int(ordinal));
                col_row.insert(
                    "is_nullable".to_string(),
                    Value::String(if def.nullable { "YES" } else { "NO" }.to_string()),
                );
                col_row.insert(
                    "data_type".to_string(),
                    Value::String(format!("{:?}", def.field_type).to_ascii_uppercase()),
                );
                columns_rows.push(col_row);
                ordinal += 1;
            }

            for (field_name, c_list) in &schema.constraints {
                if hidden_fields.contains(field_name) {
                    continue;
                }
                for (c_idx, constraint) in c_list.iter().enumerate() {
                    match constraint {
                        FieldConstraint::ForeignKey {
                            target_collection,
                            target_field,
                        } => {
                            let cname = format!("fk_{}_{}_{}", coll.name, field_name, c_idx + 1);
                            let mut tc = BTreeMap::new();
                            tc.insert(
                                "constraint_catalog".to_string(),
                                Value::String("vartadb".to_string()),
                            );
                            tc.insert(
                                "constraint_schema".to_string(),
                                Value::String("public".to_string()),
                            );
                            tc.insert("constraint_name".to_string(), Value::String(cname.clone()));
                            tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                            tc.insert(
                                "constraint_type".to_string(),
                                Value::String("FOREIGN KEY".to_string()),
                            );
                            table_constraints_rows.push(tc);

                            let mut kcu = BTreeMap::new();
                            kcu.insert("constraint_name".to_string(), Value::String(cname.clone()));
                            kcu.insert("table_name".to_string(), Value::String(coll.name.clone()));
                            kcu.insert(
                                "column_name".to_string(),
                                Value::String(field_name.clone()),
                            );
                            kcu.insert("ordinal_position".to_string(), Value::Int(1));
                            key_column_usage_rows.push(kcu);

                            let mut rc = BTreeMap::new();
                            rc.insert("constraint_name".to_string(), Value::String(cname));
                            rc.insert(
                                "unique_constraint_name".to_string(),
                                Value::String(format!("pk_{target_collection}")),
                            );
                            rc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                            rc.insert(
                                "referenced_table_name".to_string(),
                                Value::String(target_collection.clone()),
                            );
                            rc.insert(
                                "referenced_column_name".to_string(),
                                Value::String(target_field.clone()),
                            );
                            referential_constraints_rows.push(rc);
                        }
                        FieldConstraint::NonEmptyString
                        | FieldConstraint::IntRange { .. }
                        | FieldConstraint::DecimalRange { .. } => {
                            let cname = format!("chk_{}_{}_{}", coll.name, field_name, c_idx + 1);
                            let mut tc = BTreeMap::new();
                            tc.insert(
                                "constraint_catalog".to_string(),
                                Value::String("vartadb".to_string()),
                            );
                            tc.insert(
                                "constraint_schema".to_string(),
                                Value::String("public".to_string()),
                            );
                            tc.insert("constraint_name".to_string(), Value::String(cname));
                            tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                            tc.insert(
                                "constraint_type".to_string(),
                                Value::String("CHECK".to_string()),
                            );
                            table_constraints_rows.push(tc);
                        }
                    }
                }
            }

            for (cfk_idx, cfk) in schema.composite_foreign_keys.iter().enumerate() {
                if cfk.columns.iter().any(|c| hidden_fields.contains(c)) {
                    continue;
                }
                let cname = format!("fk_{}_comp_{}", coll.name, cfk_idx + 1);
                let mut tc = BTreeMap::new();
                tc.insert(
                    "constraint_catalog".to_string(),
                    Value::String("vartadb".to_string()),
                );
                tc.insert(
                    "constraint_schema".to_string(),
                    Value::String("public".to_string()),
                );
                tc.insert("constraint_name".to_string(), Value::String(cname.clone()));
                tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                tc.insert(
                    "constraint_type".to_string(),
                    Value::String("FOREIGN KEY".to_string()),
                );
                table_constraints_rows.push(tc);

                for (pos, c) in cfk.columns.iter().enumerate() {
                    let mut kcu = BTreeMap::new();
                    kcu.insert("constraint_name".to_string(), Value::String(cname.clone()));
                    kcu.insert("table_name".to_string(), Value::String(coll.name.clone()));
                    kcu.insert("column_name".to_string(), Value::String(c.clone()));
                    kcu.insert("ordinal_position".to_string(), Value::Int((pos + 1) as i64));
                    key_column_usage_rows.push(kcu);
                }

                let mut rc = BTreeMap::new();
                rc.insert("constraint_name".to_string(), Value::String(cname));
                rc.insert(
                    "unique_constraint_name".to_string(),
                    Value::String(format!("pk_{}", cfk.target_collection)),
                );
                rc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                rc.insert(
                    "referenced_table_name".to_string(),
                    Value::String(cfk.target_collection.clone()),
                );
                rc.insert(
                    "referenced_column_name".to_string(),
                    Value::String(cfk.target_fields.join(",")),
                );
                referential_constraints_rows.push(rc);
            }

            for (chk_idx, _) in schema.check_expressions.iter().enumerate() {
                let cname = format!("chk_{}_expr_{}", coll.name, chk_idx + 1);
                let mut tc = BTreeMap::new();
                tc.insert(
                    "constraint_catalog".to_string(),
                    Value::String("vartadb".to_string()),
                );
                tc.insert(
                    "constraint_schema".to_string(),
                    Value::String("public".to_string()),
                );
                tc.insert("constraint_name".to_string(), Value::String(cname));
                tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
                tc.insert(
                    "constraint_type".to_string(),
                    Value::String("CHECK".to_string()),
                );
                table_constraints_rows.push(tc);
            }
        }

        // Unique indexes -> UNIQUE constraints & KEY_COLUMN_USAGE
        for (idx_name, idx_def) in &coll.indexes {
            if !idx_def.unique {
                continue;
            }
            if idx_def.fields.iter().any(|f| hidden_fields.contains(f)) {
                continue;
            }
            let cname = format!("uq_{}_{}", coll.name, idx_name);
            let mut tc = BTreeMap::new();
            tc.insert(
                "constraint_catalog".to_string(),
                Value::String("vartadb".to_string()),
            );
            tc.insert(
                "constraint_schema".to_string(),
                Value::String("public".to_string()),
            );
            tc.insert("constraint_name".to_string(), Value::String(cname.clone()));
            tc.insert("table_name".to_string(), Value::String(coll.name.clone()));
            tc.insert(
                "constraint_type".to_string(),
                Value::String("UNIQUE".to_string()),
            );
            table_constraints_rows.push(tc);

            for (pos, f) in idx_def.fields.iter().enumerate() {
                let mut kcu = BTreeMap::new();
                kcu.insert("constraint_name".to_string(), Value::String(cname.clone()));
                kcu.insert("table_name".to_string(), Value::String(coll.name.clone()));
                kcu.insert("column_name".to_string(), Value::String(f.clone()));
                kcu.insert("ordinal_position".to_string(), Value::Int((pos + 1) as i64));
                key_column_usage_rows.push(kcu);
            }
        }

        // TABLE_PRIVILEGES for current principal
        for (perm, priv_name) in [
            (Permission::Read, "SELECT"),
            (Permission::Write, "INSERT"),
            (Permission::Write, "UPDATE"),
            (Permission::Write, "DELETE"),
        ] {
            if is_global_admin || principal.has_permission(perm, &coll.name) {
                let mut tp = BTreeMap::new();
                tp.insert("grantor".to_string(), Value::String("admin".to_string()));
                tp.insert(
                    "grantee".to_string(),
                    Value::String(principal.username.clone()),
                );
                tp.insert("table_name".to_string(), Value::String(coll.name.clone()));
                tp.insert(
                    "privilege_type".to_string(),
                    Value::String(priv_name.to_string()),
                );
                table_privileges_rows.push(tp);
            }
        }
    }

    let sql_features_rows = build_sql_features_rows();

    let mut map = BTreeMap::new();
    map.insert("information_schema.schemata".to_string(), schemata_rows);
    map.insert("information_schema.tables".to_string(), tables_rows);
    map.insert("information_schema.columns".to_string(), columns_rows);
    map.insert(
        "information_schema.table_constraints".to_string(),
        table_constraints_rows,
    );
    map.insert(
        "information_schema.key_column_usage".to_string(),
        key_column_usage_rows,
    );
    map.insert(
        "information_schema.referential_constraints".to_string(),
        referential_constraints_rows,
    );
    map.insert(
        "information_schema.table_privileges".to_string(),
        table_privileges_rows,
    );
    map.insert(
        "information_schema.sql_features".to_string(),
        sql_features_rows,
    );
    Ok(map)
}

fn build_sql_features_rows() -> Vec<BTreeMap<String, Value>> {
    // Traceable VartaDB SQL capability manifest (`OD-24`: never invent ISO Feature IDs).
    const FEATURES: &[(&str, &str, &str, &str)] = &[
        (
            "VSQL-S1-01",
            "Basic SELECT/WHERE/ORDER BY/LIMIT",
            "YES",
            "SQL S1",
        ),
        (
            "VSQL-S1-02",
            "Filtered INSERT/UPDATE/DELETE DML",
            "YES",
            "SQL S1 policy-gated",
        ),
        (
            "VSQL-S1-03",
            "Snapshot Isolation BEGIN/COMMIT/ROLLBACK",
            "YES",
            "SQL S1",
        ),
        ("VSQL-S2-01", "INNER and LEFT OUTER JOIN", "YES", "SQL S2"),
        (
            "VSQL-S2-02",
            "GROUP BY, Aggregates, and HAVING",
            "YES",
            "SQL S2",
        ),
        (
            "VSQL-S2-03",
            "DISTINCT, OFFSET, NULLS FIRST/LAST",
            "YES",
            "SQL S2",
        ),
        (
            "VSQL-S2-04",
            "Subqueries (Scalar, IN, EXISTS, Correlated)",
            "PARTIAL",
            "FROM subqueries unsupported",
        ),
        (
            "VSQL-S2-05",
            "Nonrecursive WITH CTEs",
            "YES",
            "WITH RECURSIVE unsupported",
        ),
        (
            "VSQL-S2-06",
            "Typed Constraints (PK, UNIQUE, CHECK, FK)",
            "PARTIAL",
            "Composite FK & multi-col CHECK unsupported",
        ),
        (
            "VSQL-EXT-01",
            "DECIMAL, DATE, TIMESTAMP, BYTEA, CAST, CASE",
            "YES",
            "SQLC03",
        ),
        (
            "VSQL-EXT-02",
            "RIGHT, FULL OUTER, and CROSS JOIN",
            "YES",
            "SQLC04",
        ),
        (
            "VSQL-EXT-03",
            "UNION, INTERSECT, EXCEPT (+ ALL)",
            "YES",
            "SQLC04",
        ),
        (
            "VSQL-META-01",
            "INFORMATION_SCHEMA & SQLSTATE Diagnostics",
            "YES",
            "SQLC05",
        ),
        (
            "VSQL-P3-01",
            "WINDOW Functions and WITH RECURSIVE",
            "NO",
            "Deferred to Phase 3 / SQLC08",
        ),
    ];
    FEATURES
        .iter()
        .map(|(fid, fname, sup, comment)| {
            let mut r = BTreeMap::new();
            r.insert("feature_id".to_string(), Value::String((*fid).to_string()));
            r.insert(
                "feature_name".to_string(),
                Value::String((*fname).to_string()),
            );
            r.insert("sub_feature_id".to_string(), Value::String(String::new()));
            r.insert("sub_feature_name".to_string(), Value::String(String::new()));
            r.insert(
                "is_supported".to_string(),
                Value::String((*sup).to_string()),
            );
            r.insert(
                "comments".to_string(),
                Value::String((*comment).to_string()),
            );
            r
        })
        .collect()
}
