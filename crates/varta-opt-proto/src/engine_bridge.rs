//! Real-engine bridge connecting `varta-opt-proto` cost-based plans to `varta-engine-adapter`.

use thiserror::Error;
use varta_engine_adapter::{AdapterError, AdapterQueryResult, AdapterSession, Params};

use crate::optimizer::Optimizer;
use crate::plan::{LogicalPlan, PhysicalPlan};
use crate::stats::{OptError, StatsCatalog};

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("optimizer error: {0}")]
    Optimizer(#[from] OptError),
    #[error("engine adapter error: {0}")]
    Adapter(#[from] AdapterError),
}

#[derive(Debug)]
pub struct OptimizedEngineExecution {
    pub optimized_plan: PhysicalPlan,
    pub result: AdapterQueryResult,
}

/// Optimizes a [`LogicalPlan`] with the experimental cost-based [`Optimizer`] and
/// executes the corresponding SQL statement against the real `varta-core` engine via
/// [`AdapterSession`].
pub async fn execute_sql_with_cost_explain(
    session: &mut AdapterSession,
    optimizer: &Optimizer,
    catalog: &StatsCatalog,
    logical_plan: &LogicalPlan,
    sql: &str,
    params: Params,
) -> Result<OptimizedEngineExecution, BridgeError> {
    let optimized_plan = optimizer.optimize(logical_plan, catalog)?;
    let result = session.execute_sql(sql, params).await?;
    Ok(OptimizedEngineExecution {
        optimized_plan,
        result,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use varta_engine_adapter::{
        Credentials, EncryptionKey, ExperimentalEngineAdapter, SecretString, Value as EngineValue,
    };

    use super::*;
    use crate::optimizer::OptimizerConfig;
    use crate::plan::Expr;
    use crate::stats::{ColumnStats, TableStats};

    #[tokio::test]
    async fn optimizer_bridge_executes_against_real_varta_core_engine() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let adapter = ExperimentalEngineAdapter::open_on_disk(
            tmp.path().to_path_buf(),
            EncryptionKey::from_bytes([0x42; 32]),
        )
        .await
        .expect("open");
        let pass = SecretString::new("opt-pass".to_string());
        adapter.bootstrap_owner("owner", &pass).expect("bootstrap");
        let mut sess = adapter
            .open_session(
                Credentials {
                    username: "owner".to_string(),
                    password: pass,
                },
                None,
                None,
            )
            .await
            .expect("session");

        sess.execute_sql(
            "CREATE TABLE users (_id TEXT PRIMARY KEY, dept_id BIGINT, name TEXT NOT NULL);",
            Params::new(),
        )
        .await
        .expect("create table");
        sess.execute_sql(
            "INSERT INTO users (_id, dept_id, name) VALUES ('u1', 10, 'Ayu');",
            Params::new(),
        )
        .await
        .expect("insert 1");
        sess.execute_sql(
            "INSERT INTO users (_id, dept_id, name) VALUES ('u2', 20, 'Budi');",
            Params::new(),
        )
        .await
        .expect("insert 2");

        let mut cat = StatsCatalog::new();
        let mut cols = BTreeMap::new();
        cols.insert(
            "dept_id".to_string(),
            ColumnStats {
                ndv: 2.0,
                null_frac: 0.0,
                min_val: Some(10),
                max_val: Some(20),
            },
        );
        cat.register_table(TableStats {
            name: "users".to_string(),
            row_count: 2.0,
            page_count: 1.0,
            columns: cols,
            indexes: vec![],
        })
        .expect("register");

        let opt = Optimizer::new(OptimizerConfig::default());
        let logical = LogicalPlan::Filter {
            predicate: Expr::Eq(
                Box::new(Expr::Col("dept_id".to_string())),
                Box::new(Expr::Lit(crate::plan::Value::Int(10))),
            ),
            input: Box::new(LogicalPlan::Scan {
                table: "users".to_string(),
                alias: None,
            }),
        };

        let out = execute_sql_with_cost_explain(
            &mut sess,
            &opt,
            &cat,
            &logical,
            "SELECT _id, name FROM users WHERE dept_id = 10;",
            Params::new(),
        )
        .await
        .expect("bridge exec");

        match out.result {
            AdapterQueryResult::Rows {
                rows, total_rows, ..
            } => {
                assert_eq!(total_rows, 1);
                assert_eq!(
                    rows[0].get("name"),
                    Some(&EngineValue::String("Ayu".to_string()))
                );
            }
            _ => panic!("expected rows"),
        }
    }
}
