//! Scoped `INFORMATION_SCHEMA` metadata views with principal-aware RBAC,
//! tenant isolation, and row/field policy filtering (`SQLC05`, `OD-24`).

use std::collections::BTreeMap;

use varta_catalog::FieldConstraint;
use varta_query::{BoundMergeSource, PhysicalPlan};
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
        PhysicalPlan::Merge {
            source: BoundMergeSource::Subquery { plan, .. },
            ..
        } => plan_uses_info_schema(plan),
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
            Value::String("default".to_string()),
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
    let mut constraint_column_usage_rows = Vec::new();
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
            Value::String("default".to_string()),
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
            Value::String("default".to_string()),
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
        id_col.insert("udt_name".to_string(), Value::String("text".to_string()));
        id_col.insert("character_maximum_length".to_string(), Value::Null);
        id_col.insert("numeric_precision".to_string(), Value::Null);
        id_col.insert("numeric_precision_radix".to_string(), Value::Null);
        id_col.insert("numeric_scale".to_string(), Value::Null);
        id_col.insert("datetime_precision".to_string(), Value::Null);
        id_col.insert("column_default".to_string(), Value::Null);
        id_col.insert("identity_increment".to_string(), Value::Null);
        columns_rows.push(id_col);

        let pk_name = format!("pk_{}", coll.name);
        let mut pk_tc = BTreeMap::new();
        pk_tc.insert(
            "constraint_catalog".to_string(),
            Value::String("default".to_string()),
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
        pk_kcu.insert(
            "constraint_name".to_string(),
            Value::String(pk_name.clone()),
        );
        pk_kcu.insert("table_name".to_string(), Value::String(coll.name.clone()));
        pk_kcu.insert("column_name".to_string(), Value::String("_id".to_string()));
        pk_kcu.insert("ordinal_position".to_string(), Value::Int(1));
        key_column_usage_rows.push(pk_kcu);

        let mut pk_ccu = BTreeMap::new();
        pk_ccu.insert(
            "table_catalog".to_string(),
            Value::String("default".to_string()),
        );
        pk_ccu.insert(
            "table_schema".to_string(),
            Value::String("public".to_string()),
        );
        pk_ccu.insert("table_name".to_string(), Value::String(coll.name.clone()));
        pk_ccu.insert("column_name".to_string(), Value::String("_id".to_string()));
        pk_ccu.insert(
            "constraint_catalog".to_string(),
            Value::String("default".to_string()),
        );
        pk_ccu.insert(
            "constraint_schema".to_string(),
            Value::String("public".to_string()),
        );
        pk_ccu.insert("constraint_name".to_string(), Value::String(pk_name));
        constraint_column_usage_rows.push(pk_ccu);

        if let Some(ref schema) = coll.schema {
            let mut ordinal = 2i64;
            for (field_name, def) in &schema.fields {
                if hidden_fields.contains(field_name) {
                    continue;
                }
                let mut col_row = BTreeMap::new();
                col_row.insert(
                    "table_catalog".to_string(),
                    Value::String("default".to_string()),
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
                let (_, udt_name, _) = if def.is_uuid {
                    (2950, "uuid", 16)
                } else if def.is_jsonb {
                    (3802, "jsonb", -1)
                } else {
                    pg_type_oid_for_field(def.field_type)
                };
                col_row.insert("udt_name".to_string(), Value::String(udt_name.to_string()));
                col_row.insert("character_maximum_length".to_string(), Value::Null);
                let (num_prec, num_radix, num_scale, dt_prec) = match def.field_type {
                    varta_types::FieldType::Int => {
                        (Value::Int(64), Value::Int(2), Value::Int(0), Value::Null)
                    }
                    varta_types::FieldType::Float => {
                        (Value::Int(53), Value::Int(2), Value::Null, Value::Null)
                    }
                    varta_types::FieldType::Decimal => {
                        (Value::Int(38), Value::Int(10), Value::Int(10), Value::Null)
                    }
                    varta_types::FieldType::Timestamp => {
                        (Value::Null, Value::Null, Value::Null, Value::Int(6))
                    }
                    _ => (Value::Null, Value::Null, Value::Null, Value::Null),
                };
                col_row.insert("numeric_precision".to_string(), num_prec);
                col_row.insert("numeric_precision_radix".to_string(), num_radix);
                col_row.insert("numeric_scale".to_string(), num_scale);
                col_row.insert("datetime_precision".to_string(), dt_prec);
                col_row.insert(
                    "column_default".to_string(),
                    if def.default_gen_uuid {
                        Value::String("gen_random_uuid()".to_string())
                    } else {
                        Value::Null
                    },
                );
                col_row.insert(
                    "identity_increment".to_string(),
                    match &def.identity {
                        Some(id_def) => cat
                            .get_sequence("public", &id_def.sequence_name)
                            .ok()
                            .map(|seq| Value::String(seq.increment.to_string()))
                            .unwrap_or(Value::Null),
                        None => Value::Null,
                    },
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
                                Value::String("default".to_string()),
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

                            if is_global_admin
                                || principal.has_permission(Permission::Read, target_collection)
                            {
                                let mut ccu = BTreeMap::new();
                                ccu.insert(
                                    "table_catalog".to_string(),
                                    Value::String("default".to_string()),
                                );
                                ccu.insert(
                                    "table_schema".to_string(),
                                    Value::String("public".to_string()),
                                );
                                ccu.insert(
                                    "table_name".to_string(),
                                    Value::String(target_collection.clone()),
                                );
                                ccu.insert(
                                    "column_name".to_string(),
                                    Value::String(target_field.clone()),
                                );
                                ccu.insert(
                                    "constraint_catalog".to_string(),
                                    Value::String("default".to_string()),
                                );
                                ccu.insert(
                                    "constraint_schema".to_string(),
                                    Value::String("public".to_string()),
                                );
                                ccu.insert(
                                    "constraint_name".to_string(),
                                    Value::String(cname.clone()),
                                );
                                constraint_column_usage_rows.push(ccu);
                            }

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
                                Value::String("default".to_string()),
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
                    Value::String("default".to_string()),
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
                    Value::String("default".to_string()),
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
                Value::String("default".to_string()),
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

                let mut ccu = BTreeMap::new();
                ccu.insert(
                    "table_catalog".to_string(),
                    Value::String("default".to_string()),
                );
                ccu.insert(
                    "table_schema".to_string(),
                    Value::String("public".to_string()),
                );
                ccu.insert("table_name".to_string(), Value::String(coll.name.clone()));
                ccu.insert("column_name".to_string(), Value::String(f.clone()));
                ccu.insert(
                    "constraint_catalog".to_string(),
                    Value::String("default".to_string()),
                );
                ccu.insert(
                    "constraint_schema".to_string(),
                    Value::String("public".to_string()),
                );
                ccu.insert("constraint_name".to_string(), Value::String(cname.clone()));
                constraint_column_usage_rows.push(ccu);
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
        "information_schema.constraint_column_usage".to_string(),
        constraint_column_usage_rows,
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

    let mut dual_row = BTreeMap::new();
    dual_row.insert("DUMMY".to_string(), Value::String("X".to_string()));
    dual_row.insert("dummy".to_string(), Value::String("X".to_string()));
    map.insert("dual".to_string(), vec![dual_row.clone()]);
    map.insert("sys.dual".to_string(), vec![dual_row]);

    let mut sysdummy_row = BTreeMap::new();
    sysdummy_row.insert("IBMREQD".to_string(), Value::String("Y".to_string()));
    sysdummy_row.insert("ibmreqd".to_string(), Value::String("Y".to_string()));
    map.insert("sysibm.sysdummy1".to_string(), vec![sysdummy_row]);

    // Oracle 19c dictionary projections (strictly derived from RBAC/tenant-filtered tables_rows).
    let oracle_tables: Vec<BTreeMap<String, Value>> = map
        .get("information_schema.tables")
        .into_iter()
        .flatten()
        .map(|row| {
            let tname = row.get("table_name").cloned().unwrap_or(Value::Null);
            let mut r = BTreeMap::new();
            r.insert(
                "OWNER".to_string(),
                Value::String(principal.username.clone()),
            );
            r.insert(
                "owner".to_string(),
                Value::String(principal.username.clone()),
            );
            r.insert("TABLE_NAME".to_string(), tname.clone());
            r.insert("table_name".to_string(), tname);
            r.insert(
                "TABLESPACE_NAME".to_string(),
                Value::String("VARTADB".to_string()),
            );
            r.insert("STATUS".to_string(), Value::String("VALID".to_string()));
            r
        })
        .collect();
    map.insert("user_tables".to_string(), oracle_tables.clone());
    map.insert("all_tables".to_string(), oracle_tables.clone());
    map.insert("sys.all_tables".to_string(), oracle_tables);

    // Oracle 19c column dictionary projections (strictly derived from RBAC/hidden-field-filtered rows).
    let oracle_tab_columns: Vec<BTreeMap<String, Value>> = map
        .get("information_schema.columns")
        .into_iter()
        .flatten()
        .map(|row| {
            let tname = row.get("table_name").cloned().unwrap_or(Value::Null);
            let cname = row.get("column_name").cloned().unwrap_or(Value::Null);
            let dtype = row.get("data_type").cloned().unwrap_or(Value::Null);
            let nullable = row.get("is_nullable").cloned().unwrap_or(Value::Null);
            let mut r = BTreeMap::new();
            r.insert(
                "OWNER".to_string(),
                Value::String(principal.username.clone()),
            );
            r.insert("TABLE_NAME".to_string(), tname.clone());
            r.insert("table_name".to_string(), tname);
            r.insert("COLUMN_NAME".to_string(), cname.clone());
            r.insert("column_name".to_string(), cname);
            r.insert("DATA_TYPE".to_string(), dtype.clone());
            r.insert("data_type".to_string(), dtype);
            r.insert("NULLABLE".to_string(), nullable);
            r
        })
        .collect();
    map.insert("user_tab_columns".to_string(), oracle_tab_columns.clone());
    map.insert("all_tab_columns".to_string(), oracle_tab_columns.clone());
    map.insert("sys.all_tab_columns".to_string(), oracle_tab_columns);

    // IBM Db2 LUW SYSCAT projections (strictly derived from RBAC/tenant/hidden-field-filtered rows).
    let syscat_tables: Vec<BTreeMap<String, Value>> = map
        .get("information_schema.tables")
        .into_iter()
        .flatten()
        .map(|row| {
            let tname = row.get("table_name").cloned().unwrap_or(Value::Null);
            let mut r = BTreeMap::new();
            r.insert("TABSCHEMA".to_string(), Value::String("PUBLIC".to_string()));
            r.insert("tabschema".to_string(), Value::String("PUBLIC".to_string()));
            r.insert("TABNAME".to_string(), tname.clone());
            r.insert("tabname".to_string(), tname);
            r.insert("TYPE".to_string(), Value::String("T".to_string()));
            r.insert("type".to_string(), Value::String("T".to_string()));
            r
        })
        .collect();
    map.insert("syscat.tables".to_string(), syscat_tables);

    let syscat_columns: Vec<BTreeMap<String, Value>> = map
        .get("information_schema.columns")
        .into_iter()
        .flatten()
        .map(|row| {
            let tname = row.get("table_name").cloned().unwrap_or(Value::Null);
            let cname = row.get("column_name").cloned().unwrap_or(Value::Null);
            let dtype = row.get("data_type").cloned().unwrap_or(Value::Null);
            let nullable = row.get("is_nullable").cloned().unwrap_or(Value::Null);
            let mut r = BTreeMap::new();
            r.insert("TABSCHEMA".to_string(), Value::String("PUBLIC".to_string()));
            r.insert("tabschema".to_string(), Value::String("PUBLIC".to_string()));
            r.insert("TABNAME".to_string(), tname.clone());
            r.insert("tabname".to_string(), tname);
            r.insert("COLNAME".to_string(), cname.clone());
            r.insert("colname".to_string(), cname);
            r.insert("TYPENAME".to_string(), dtype.clone());
            r.insert("typename".to_string(), dtype);
            r.insert("NULLS".to_string(), nullable);
            r
        })
        .collect();
    map.insert("syscat.columns".to_string(), syscat_columns);

    let mut syscat_indexes: Vec<BTreeMap<String, Value>> = Vec::new();
    for coll_name in cat.list_collections() {
        let Ok(coll) = cat.get_collection(coll_name) else {
            continue;
        };
        if !is_global_admin && !principal.has_permission(Permission::Read, &coll.name) {
            continue;
        }
        for idx_field in coll.indexes.keys() {
            let mut r = BTreeMap::new();
            r.insert("INDSCHEMA".to_string(), Value::String("PUBLIC".to_string()));
            r.insert(
                "INDNAME".to_string(),
                Value::String(format!("{}_{}_idx", coll.name, idx_field)),
            );
            r.insert("TABSCHEMA".to_string(), Value::String("PUBLIC".to_string()));
            r.insert("TABNAME".to_string(), Value::String(coll.name.clone()));
            r.insert("tabname".to_string(), Value::String(coll.name.clone()));
            r.insert(
                "COLNAMES".to_string(),
                Value::String(format!("+{idx_field}")),
            );
            r.insert("UNIQUERULE".to_string(), Value::String("D".to_string()));
            syscat_indexes.push(r);
        }
    }
    map.insert("syscat.indexes".to_string(), syscat_indexes);

    populate_pg_catalog_views(&cat, principal, &mut map);
    Ok(map)
}

fn pg_type_oid_for_field(ft: varta_types::FieldType) -> (i64, &'static str, i64) {
    match ft {
        varta_types::FieldType::String => (25, "text", -1),
        varta_types::FieldType::Int => (20, "int8", 8),
        varta_types::FieldType::Float => (701, "float8", 8),
        varta_types::FieldType::Bool => (16, "bool", 1),
        varta_types::FieldType::Decimal => (1700, "numeric", -1),
        varta_types::FieldType::Timestamp => (1184, "timestamptz", 8),
        varta_types::FieldType::Bytes => (17, "bytea", -1),
        varta_types::FieldType::Array => (1009, "_text", -1),
        varta_types::FieldType::Object | varta_types::FieldType::JsonNull => (3802, "jsonb", -1),
        varta_types::FieldType::Null => (25, "text", -1),
    }
}

fn stable_pg_oid(name: &str, salt: i64) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    16384 + ((h as i64).abs() % 1_000_000) + salt
}

fn insert_pg_view(
    map: &mut BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    name: &str,
    rows: Vec<BTreeMap<String, Value>>,
) {
    map.insert(format!("pg_catalog.{name}"), rows.clone());
    map.insert(name.to_string(), rows);
}

fn populate_pg_catalog_views(
    cat: &varta_catalog::Catalog,
    principal: &Principal,
    map: &mut BTreeMap<String, Vec<BTreeMap<String, Value>>>,
) {
    let is_global_admin = principal.has_permission(Permission::Admin, "*");

    // 1. pg_namespace
    let mut pg_namespace = Vec::new();
    for (oid, nspname, owner) in [
        (11i64, "pg_catalog", 10i64),
        (2200i64, "public", 10i64),
        (13442i64, "information_schema", 10i64),
    ] {
        let mut r = BTreeMap::new();
        r.insert("oid".to_string(), Value::Int(oid));
        r.insert("nspname".to_string(), Value::String(nspname.to_string()));
        r.insert("nspowner".to_string(), Value::Int(owner));
        pg_namespace.push(r);
    }
    insert_pg_view(map, "pg_namespace", pg_namespace);

    // 2. pg_type (native VartaDB-supported types only — never fabricate hstore or unsupported extensions)
    let mut pg_type = Vec::new();
    let core_types: &[(i64, &str, i64, &str, i64)] = &[
        (16, "bool", 1, "b", 1000),
        (17, "bytea", -1, "b", 1001),
        (20, "int8", 8, "b", 1016),
        (21, "int2", 2, "b", 1005),
        (23, "int4", 4, "b", 1007),
        (25, "text", -1, "b", 1009),
        (700, "float4", 4, "b", 1021),
        (701, "float8", 8, "b", 1022),
        (1043, "varchar", -1, "b", 1015),
        (1082, "date", 4, "b", 1182),
        (1114, "timestamp", 8, "b", 1115),
        (1184, "timestamptz", 8, "b", 1185),
        (1700, "numeric", -1, "b", 1231),
        (2950, "uuid", 16, "b", 2951),
        (3802, "jsonb", -1, "b", 3807),
        (1009, "_text", -1, "b", 0),
    ];
    for &(oid, typname, typlen, typtype, typarray) in core_types {
        let mut r = BTreeMap::new();
        r.insert("oid".to_string(), Value::Int(oid));
        r.insert("typname".to_string(), Value::String(typname.to_string()));
        r.insert("typnamespace".to_string(), Value::Int(11));
        r.insert("typowner".to_string(), Value::Int(10));
        r.insert("typlen".to_string(), Value::Int(typlen));
        r.insert("typtype".to_string(), Value::String(typtype.to_string()));
        r.insert("typbasetype".to_string(), Value::Int(0));
        r.insert("typtypmod".to_string(), Value::Int(-1));
        r.insert("typarray".to_string(), Value::Int(typarray));
        r.insert("typnotnull".to_string(), Value::Bool(false));
        pg_type.push(r);
    }
    insert_pg_view(map, "pg_type", pg_type);

    // 3. pg_class, pg_attribute, pg_constraint, pg_index derived from actual Catalog
    let mut pg_class = Vec::new();
    let mut pg_attribute = Vec::new();
    let mut pg_constraint = Vec::new();
    let mut pg_index = Vec::new();

    for coll_name in cat.list_collections() {
        let Ok(coll) = cat.get_collection(coll_name) else {
            continue;
        };
        if !is_global_admin && !principal.has_permission(Permission::Read, &coll.name) {
            continue;
        }
        let rel_oid = stable_pg_oid(&coll.name, 0);
        let mut cr = BTreeMap::new();
        cr.insert("oid".to_string(), Value::Int(rel_oid));
        cr.insert("relname".to_string(), Value::String(coll.name.clone()));
        cr.insert("relnamespace".to_string(), Value::Int(2200));
        cr.insert("relkind".to_string(), Value::String("r".to_string()));
        cr.insert("relowner".to_string(), Value::Int(10));
        cr.insert(
            "relhasindex".to_string(),
            Value::Bool(!coll.indexes.is_empty()),
        );
        cr.insert("relpersistence".to_string(), Value::String("p".to_string()));
        pg_class.push(cr);

        let mut attnum = 1i64;
        let mut id_attr = BTreeMap::new();
        id_attr.insert("attrelid".to_string(), Value::Int(rel_oid));
        id_attr.insert("attname".to_string(), Value::String("_id".to_string()));
        id_attr.insert("atttypid".to_string(), Value::Int(25));
        id_attr.insert("atttypmod".to_string(), Value::Int(-1));
        id_attr.insert("attlen".to_string(), Value::Int(-1));
        id_attr.insert("attnum".to_string(), Value::Int(attnum));
        id_attr.insert("attnotnull".to_string(), Value::Bool(true));
        id_attr.insert("atthasdef".to_string(), Value::Bool(false));
        id_attr.insert("attisdropped".to_string(), Value::Bool(false));
        pg_attribute.push(id_attr);

        // Primary key constraint on _id
        let mut pk_con = BTreeMap::new();
        pk_con.insert(
            "oid".to_string(),
            Value::Int(stable_pg_oid(&coll.name, 100)),
        );
        pk_con.insert(
            "conname".to_string(),
            Value::String(format!("{}_pkey", coll.name)),
        );
        pk_con.insert("connamespace".to_string(), Value::Int(2200));
        pk_con.insert("contype".to_string(), Value::String("p".to_string()));
        pk_con.insert("conrelid".to_string(), Value::Int(rel_oid));
        pk_con.insert("confrelid".to_string(), Value::Int(0));
        pg_constraint.push(pk_con);

        if let Some(ref schema) = coll.schema {
            for (fname, fdef) in &schema.fields {
                if fname == "_id" {
                    continue;
                }
                attnum += 1;
                let (typid, _typname, typlen) = pg_type_oid_for_field(fdef.field_type);
                let mut ar = BTreeMap::new();
                ar.insert("attrelid".to_string(), Value::Int(rel_oid));
                ar.insert("attname".to_string(), Value::String(fname.clone()));
                ar.insert("atttypid".to_string(), Value::Int(typid));
                ar.insert("atttypmod".to_string(), Value::Int(-1));
                ar.insert("attlen".to_string(), Value::Int(typlen));
                ar.insert("attnum".to_string(), Value::Int(attnum));
                ar.insert(
                    "attnotnull".to_string(),
                    Value::Bool(fdef.required || !fdef.nullable),
                );
                ar.insert("atthasdef".to_string(), Value::Bool(false));
                ar.insert("attisdropped".to_string(), Value::Bool(false));
                pg_attribute.push(ar);
            }
            for (fname, fconstraints) in &schema.constraints {
                for c in fconstraints {
                    if let FieldConstraint::ForeignKey {
                        target_collection, ..
                    } = c
                    {
                        let mut fk = BTreeMap::new();
                        fk.insert(
                            "oid".to_string(),
                            Value::Int(stable_pg_oid(&format!("{}.{fname}", coll.name), 200)),
                        );
                        fk.insert(
                            "conname".to_string(),
                            Value::String(format!("{}_{fname}_fkey", coll.name)),
                        );
                        fk.insert("connamespace".to_string(), Value::Int(2200));
                        fk.insert("contype".to_string(), Value::String("f".to_string()));
                        fk.insert("conrelid".to_string(), Value::Int(rel_oid));
                        fk.insert(
                            "confrelid".to_string(),
                            Value::Int(stable_pg_oid(target_collection, 0)),
                        );
                        pg_constraint.push(fk);
                    }
                }
            }
        }

        for (idx_i, (idx_field, idx_def)) in coll.indexes.iter().enumerate() {
            let idx_oid =
                stable_pg_oid(&format!("{}.{}", coll.name, idx_field), 300 + idx_i as i64);
            let mut ir = BTreeMap::new();
            ir.insert("indexrelid".to_string(), Value::Int(idx_oid));
            ir.insert("indrelid".to_string(), Value::Int(rel_oid));
            ir.insert("indisunique".to_string(), Value::Bool(idx_def.unique));
            ir.insert("indisprimary".to_string(), Value::Bool(false));
            pg_index.push(ir);

            let mut icr = BTreeMap::new();
            icr.insert("oid".to_string(), Value::Int(idx_oid));
            icr.insert(
                "relname".to_string(),
                Value::String(format!("{}_{}_idx", coll.name, idx_field)),
            );
            icr.insert("relnamespace".to_string(), Value::Int(2200));
            icr.insert("relkind".to_string(), Value::String("i".to_string()));
            icr.insert("relowner".to_string(), Value::Int(10));
            icr.insert("relhasindex".to_string(), Value::Bool(false));
            icr.insert("relpersistence".to_string(), Value::String("p".to_string()));
            pg_class.push(icr);
        }
    }

    insert_pg_view(map, "pg_class", pg_class);
    insert_pg_view(map, "pg_attribute", pg_attribute);
    insert_pg_view(map, "pg_constraint", pg_constraint);
    insert_pg_view(map, "pg_index", pg_index);

    // 4. pg_database
    let mut pg_database = Vec::new();
    let mut db_row = BTreeMap::new();
    db_row.insert("oid".to_string(), Value::Int(1));
    db_row.insert("datname".to_string(), Value::String("default".to_string()));
    db_row.insert("datdba".to_string(), Value::Int(10));
    db_row.insert("encoding".to_string(), Value::Int(6));
    db_row.insert("datallowconn".to_string(), Value::Bool(true));
    pg_database.push(db_row);
    insert_pg_view(map, "pg_database", pg_database);

    // 5. pg_proc (empty unless functions registered; never fabricate unsupported procs)
    insert_pg_view(map, "pg_proc", Vec::new());

    // 5b. pg_description (empty unless column/table comments are stored)
    insert_pg_view(map, "pg_description", Vec::new());

    // 6. pg_roles (principal-scoped)
    let mut pg_roles = Vec::new();
    let mut role_row = BTreeMap::new();
    role_row.insert("oid".to_string(), Value::Int(10));
    role_row.insert(
        "rolname".to_string(),
        Value::String(principal.username.clone()),
    );
    role_row.insert("rolsuper".to_string(), Value::Bool(is_global_admin));
    role_row.insert("rolcanlogin".to_string(), Value::Bool(true));
    pg_roles.push(role_row);
    insert_pg_view(map, "pg_roles", pg_roles);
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
