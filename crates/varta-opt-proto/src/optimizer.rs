use std::collections::{HashMap, HashSet};

use crate::plan::{EstimatedCost, Expr, JoinKind, LogicalPlan, PhysicalPlan, Value};
use crate::stats::{OptError, StatsCatalog, TableStats};

/// Bounded optimizer configuration to prevent exponential search blowup.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OptimizerConfig {
    pub max_expr_depth: usize,
    pub max_join_relations: usize,
    pub max_search_steps: usize,
    pub seq_page_cost: f64,
    pub index_lookup_cost: f64,
    pub cpu_tuple_cost: f64,
    pub hash_build_cost: f64,
    pub hash_probe_cost: f64,
}

impl Default for OptimizerConfig {
    fn default() -> Self {
        Self {
            max_expr_depth: 64,
            max_join_relations: 8,
            max_search_steps: 2048,
            seq_page_cost: 1.0,
            index_lookup_cost: 0.25,
            cpu_tuple_cost: 0.01,
            hash_build_cost: 0.05,
            hash_probe_cost: 0.02,
        }
    }
}

/// Cached physical plan tied to a catalog epoch for automatic invalidation.
#[derive(Debug, Clone)]
struct CachedPlanEntry {
    epoch: u64,
    plan: PhysicalPlan,
}

/// Plan cache that invalidates entries when catalog statistics or indexes change.
#[derive(Debug, Default)]
pub struct PlanCache {
    entries: HashMap<u64, CachedPlanEntry>,
    pub hits: u64,
    pub misses: u64,
    pub invalidations: u64,
}

impl PlanCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_optimize(
        &mut self,
        key: u64,
        logical: &LogicalPlan,
        catalog: &StatsCatalog,
        config: &OptimizerConfig,
    ) -> Result<PhysicalPlan, OptError> {
        if let Some(entry) = self.entries.get(&key) {
            if entry.epoch == catalog.epoch {
                self.hits += 1;
                return Ok(entry.plan.clone());
            }
            self.invalidations += 1;
        } else {
            self.misses += 1;
        }
        let plan = Optimizer::new(*config).optimize(logical, catalog)?;
        self.entries.insert(
            key,
            CachedPlanEntry {
                epoch: catalog.epoch,
                plan: plan.clone(),
            },
        );
        Ok(plan)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Experimental cost-based query optimizer.
#[derive(Debug, Clone)]
pub struct Optimizer {
    config: OptimizerConfig,
}

impl Optimizer {
    pub fn new(config: OptimizerConfig) -> Self {
        Self { config }
    }

    /// Optimize a logical plan into a physical plan.
    pub fn optimize(
        &self,
        logical: &LogicalPlan,
        catalog: &StatsCatalog,
    ) -> Result<PhysicalPlan, OptError> {
        self.validate_logical(logical)?;
        let rewritten = self.push_down_predicates(logical);
        let mut steps = 0usize;
        self.to_physical(&rewritten, catalog, &mut steps)
    }

    fn validate_logical(&self, plan: &LogicalPlan) -> Result<(), OptError> {
        match plan {
            LogicalPlan::Scan { .. } => Ok(()),
            LogicalPlan::Filter { input, predicate } => {
                let d = predicate.depth();
                if d > self.config.max_expr_depth {
                    return Err(OptError::ExprDepthExceeded {
                        depth: d,
                        max_depth: self.config.max_expr_depth,
                    });
                }
                self.validate_logical(input)
            }
            LogicalPlan::Join {
                left, right, on, ..
            } => {
                if let Some(expr) = on {
                    let d = expr.depth();
                    if d > self.config.max_expr_depth {
                        return Err(OptError::ExprDepthExceeded {
                            depth: d,
                            max_depth: self.config.max_expr_depth,
                        });
                    }
                }
                self.validate_logical(left)?;
                self.validate_logical(right)
            }
            LogicalPlan::Project { input, .. }
            | LogicalPlan::Aggregate { input, .. }
            | LogicalPlan::Limit { input, .. } => self.validate_logical(input),
        }
    }

    /// Collect output column prefixes/names produced by a logical subtree.
    fn output_columns_hint(&self, plan: &LogicalPlan) -> HashSet<String> {
        let mut out = HashSet::new();
        self.collect_table_prefixes(plan, &mut out);
        out
    }

    fn collect_table_prefixes(&self, plan: &LogicalPlan, out: &mut HashSet<String>) {
        match plan {
            LogicalPlan::Scan { table, alias } => {
                out.insert(alias.as_deref().unwrap_or(table).to_string());
            }
            LogicalPlan::Filter { input, .. }
            | LogicalPlan::Project { input, .. }
            | LogicalPlan::Aggregate { input, .. }
            | LogicalPlan::Limit { input, .. } => self.collect_table_prefixes(input, out),
            LogicalPlan::Join { left, right, .. } => {
                self.collect_table_prefixes(left, out);
                self.collect_table_prefixes(right, out);
            }
        }
    }

    fn expr_fits_prefixes(&self, expr: &Expr, prefixes: &HashSet<String>) -> bool {
        let mut cols = Vec::new();
        expr.referenced_columns(&mut cols);
        cols.iter().all(|c| {
            if let Some((prefix, _)) = c.split_once('.') {
                prefixes.contains(prefix)
            } else {
                // Unqualified column only safe if single relation in scope
                prefixes.len() <= 1
            }
        })
    }

    /// Push Filter predicates down through Project and Inner Join nodes.
    fn push_down_predicates(&self, plan: &LogicalPlan) -> LogicalPlan {
        match plan {
            LogicalPlan::Filter { input, predicate } => {
                let pushed_input = self.push_down_predicates(input);
                match pushed_input {
                    LogicalPlan::Project {
                        input: inner,
                        columns,
                    } => {
                        let inner_filter = LogicalPlan::Filter {
                            input: inner,
                            predicate: predicate.clone(),
                        };
                        LogicalPlan::Project {
                            input: Box::new(self.push_down_predicates(&inner_filter)),
                            columns,
                        }
                    }
                    LogicalPlan::Join {
                        left,
                        right,
                        kind: JoinKind::Inner,
                        on,
                    } => {
                        let conjuncts = split_conjuncts(predicate);
                        let left_prefixes = self.output_columns_hint(&left);
                        let right_prefixes = self.output_columns_hint(&right);
                        let mut left_preds = Vec::new();
                        let mut right_preds = Vec::new();
                        let mut remaining = Vec::new();

                        for c in conjuncts {
                            let in_left = self.expr_fits_prefixes(&c, &left_prefixes);
                            let in_right = self.expr_fits_prefixes(&c, &right_prefixes);
                            if in_left && !in_right {
                                left_preds.push(c);
                            } else if in_right && !in_left {
                                right_preds.push(c);
                            } else {
                                remaining.push(c);
                            }
                        }

                        let new_left = if let Some(lp) = combine_conjuncts(left_preds) {
                            Box::new(self.push_down_predicates(&LogicalPlan::Filter {
                                input: left,
                                predicate: lp,
                            }))
                        } else {
                            left
                        };
                        let new_right = if let Some(rp) = combine_conjuncts(right_preds) {
                            Box::new(self.push_down_predicates(&LogicalPlan::Filter {
                                input: right,
                                predicate: rp,
                            }))
                        } else {
                            right
                        };

                        let joined = LogicalPlan::Join {
                            left: new_left,
                            right: new_right,
                            kind: JoinKind::Inner,
                            on,
                        };
                        if let Some(rem) = combine_conjuncts(remaining) {
                            LogicalPlan::Filter {
                                input: Box::new(joined),
                                predicate: rem,
                            }
                        } else {
                            joined
                        }
                    }
                    other => LogicalPlan::Filter {
                        input: Box::new(other),
                        predicate: predicate.clone(),
                    },
                }
            }
            LogicalPlan::Join {
                left,
                right,
                kind,
                on,
            } => LogicalPlan::Join {
                left: Box::new(self.push_down_predicates(left)),
                right: Box::new(self.push_down_predicates(right)),
                kind: *kind,
                on: on.clone(),
            },
            LogicalPlan::Project { input, columns } => LogicalPlan::Project {
                input: Box::new(self.push_down_predicates(input)),
                columns: columns.clone(),
            },
            LogicalPlan::Aggregate {
                input,
                group_by,
                aggs,
            } => LogicalPlan::Aggregate {
                input: Box::new(self.push_down_predicates(input)),
                group_by: group_by.clone(),
                aggs: aggs.clone(),
            },
            LogicalPlan::Limit { input, limit } => LogicalPlan::Limit {
                input: Box::new(self.push_down_predicates(input)),
                limit: *limit,
            },
            LogicalPlan::Scan { .. } => plan.clone(),
        }
    }

    fn to_physical(
        &self,
        plan: &LogicalPlan,
        catalog: &StatsCatalog,
        steps: &mut usize,
    ) -> Result<PhysicalPlan, OptError> {
        *steps += 1;
        if *steps > self.config.max_search_steps {
            return Err(OptError::SearchBudgetExhausted {
                budget: self.config.max_search_steps,
            });
        }

        match plan {
            LogicalPlan::Scan { table, alias } => {
                let stats = catalog.get_table(table)?;
                let cost = self.seq_scan_cost(stats, 1.0);
                Ok(PhysicalPlan::SeqScan {
                    table: table.clone(),
                    alias: alias.clone(),
                    pushed_predicate: None,
                    cost,
                })
            }
            LogicalPlan::Filter { input, predicate } => {
                if let LogicalPlan::Scan { table, alias } = input.as_ref() {
                    let stats = catalog.get_table(table)?;
                    return Ok(self.best_scan_with_filter(table, alias, predicate, stats));
                }
                let child = self.to_physical(input, catalog, steps)?;
                let child_cost = child.cost();
                let sel = estimate_selectivity(predicate, None);
                let est_rows = (child_cost.est_rows * sel).max(1.0);
                let cpu = child_cost.cpu + child_cost.est_rows * self.config.cpu_tuple_cost;
                let cost = EstimatedCost {
                    cpu,
                    io: child_cost.io,
                    total: cpu + child_cost.io,
                    est_rows,
                };
                Ok(PhysicalPlan::Filter {
                    input: Box::new(child),
                    predicate: predicate.clone(),
                    cost,
                })
            }
            LogicalPlan::Join {
                left,
                right,
                kind,
                on,
            } => {
                if *kind == JoinKind::Inner {
                    return self.optimize_inner_join_chain(plan, catalog, steps);
                }
                let l_phys = self.to_physical(left, catalog, steps)?;
                let r_phys = self.to_physical(right, catalog, steps)?;
                Ok(self.pick_best_join(l_phys, r_phys, *kind, on.clone()))
            }
            LogicalPlan::Project { input, columns } => {
                let child = self.to_physical(input, catalog, steps)?;
                let c = child.cost();
                let cpu = c.cpu + c.est_rows * (self.config.cpu_tuple_cost * 0.25);
                Ok(PhysicalPlan::Project {
                    input: Box::new(child),
                    columns: columns.clone(),
                    cost: EstimatedCost {
                        cpu,
                        io: c.io,
                        total: cpu + c.io,
                        est_rows: c.est_rows,
                    },
                })
            }
            LogicalPlan::Aggregate {
                input,
                group_by,
                aggs,
            } => {
                let child = self.to_physical(input, catalog, steps)?;
                let c = child.cost();
                let est_groups = if group_by.is_empty() {
                    1.0
                } else {
                    (c.est_rows * 0.25).max(1.0)
                };
                let cpu = c.cpu + c.est_rows * self.config.hash_build_cost;
                Ok(PhysicalPlan::HashAggregate {
                    input: Box::new(child),
                    group_by: group_by.clone(),
                    aggs: aggs.clone(),
                    cost: EstimatedCost {
                        cpu,
                        io: c.io,
                        total: cpu + c.io,
                        est_rows: est_groups,
                    },
                })
            }
            LogicalPlan::Limit { input, limit } => {
                let child = self.to_physical(input, catalog, steps)?;
                let c = child.cost();
                let est_rows = c.est_rows.min(*limit as f64);
                Ok(PhysicalPlan::Limit {
                    input: Box::new(child),
                    limit: *limit,
                    cost: EstimatedCost {
                        cpu: c.cpu,
                        io: c.io,
                        total: c.total,
                        est_rows,
                    },
                })
            }
        }
    }

    fn best_scan_with_filter(
        &self,
        table: &str,
        alias: &Option<String>,
        predicate: &Expr,
        stats: &TableStats,
    ) -> PhysicalPlan {
        let sel = estimate_selectivity(predicate, Some(stats));
        let seq_cost = self.seq_scan_cost(stats, sel);

        // Check if an equality predicate matches an indexed column
        let conjuncts = split_conjuncts(predicate);
        for (idx_pos, cond) in conjuncts.iter().enumerate() {
            if let Some((col, val)) = extract_col_eq_lit(cond) {
                let bare_col = col.split('.').next_back().unwrap_or(&col);
                if let Some(index) = stats.has_index_on(bare_col) {
                    let idx_sel = if index.unique {
                        1.0 / stats.row_count.max(1.0)
                    } else {
                        estimate_selectivity(cond, Some(stats))
                    };
                    let est_rows = (stats.row_count * idx_sel).max(1.0);
                    let io = self.config.index_lookup_cost + est_rows * 0.05;
                    let cpu = est_rows * self.config.cpu_tuple_cost;
                    let idx_cost = EstimatedCost {
                        cpu,
                        io,
                        total: cpu + io,
                        est_rows,
                    };

                    if idx_cost.total < seq_cost.total {
                        let residual: Vec<Expr> = conjuncts
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i != idx_pos)
                            .map(|(_, e)| e.clone())
                            .collect();
                        let final_rows = (stats.row_count * sel).max(1.0);
                        return PhysicalPlan::IndexScan {
                            table: table.to_string(),
                            alias: alias.clone(),
                            index_name: index.name.clone(),
                            column: bare_col.to_string(),
                            lookup_value: val,
                            residual_predicate: combine_conjuncts(residual),
                            cost: EstimatedCost {
                                est_rows: final_rows,
                                ..idx_cost
                            },
                        };
                    }
                }
            }
        }

        PhysicalPlan::SeqScan {
            table: table.to_string(),
            alias: alias.clone(),
            pushed_predicate: Some(predicate.clone()),
            cost: seq_cost,
        }
    }

    fn seq_scan_cost(&self, stats: &TableStats, selectivity: f64) -> EstimatedCost {
        let io = stats.page_count.max(1.0) * self.config.seq_page_cost;
        let cpu = stats.row_count * self.config.cpu_tuple_cost;
        let est_rows = (stats.row_count * selectivity).max(1.0);
        EstimatedCost {
            cpu,
            io,
            total: cpu + io,
            est_rows,
        }
    }

    /// Flatten inner join tree, bound relation count, and order joins greedily by estimated cardinality/cost.
    fn optimize_inner_join_chain(
        &self,
        plan: &LogicalPlan,
        catalog: &StatsCatalog,
        steps: &mut usize,
    ) -> Result<PhysicalPlan, OptError> {
        let mut relations = Vec::new();
        let mut join_predicates = Vec::new();
        collect_inner_join_inputs(plan, &mut relations, &mut join_predicates);

        if relations.len() > self.config.max_join_relations {
            return Err(OptError::JoinBoundExceeded {
                count: relations.len(),
                max_relations: self.config.max_join_relations,
            });
        }

        let mut phys_rels: Vec<(PhysicalPlan, HashSet<String>)> =
            Vec::with_capacity(relations.len());
        for rel in relations {
            let prefixes = self.output_columns_hint(&rel);
            let phys = self.to_physical(&rel, catalog, steps)?;
            phys_rels.push((phys, prefixes));
        }

        // Start with the smallest-cardinality relation
        phys_rels.sort_by(|a, b| {
            a.0.cost()
                .est_rows
                .partial_cmp(&b.0.cost().est_rows)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let (mut current_plan, mut current_prefixes) = phys_rels.remove(0);

        while !phys_rels.is_empty() {
            *steps += 1;
            if *steps > self.config.max_search_steps {
                return Err(OptError::SearchBudgetExhausted {
                    budget: self.config.max_search_steps,
                });
            }

            let mut best_idx = 0usize;
            let mut best_candidate: Option<PhysicalPlan> = None;
            let mut best_used_preds: Vec<usize> = Vec::new();

            for (idx, (cand_plan, cand_prefixes)) in phys_rels.iter().enumerate() {
                let mut combined_prefixes = current_prefixes.clone();
                combined_prefixes.extend(cand_prefixes.iter().cloned());

                let mut applicable = Vec::new();
                let mut used_indices = Vec::new();
                for (p_idx, pred) in join_predicates.iter().enumerate() {
                    if self.expr_fits_prefixes(pred, &combined_prefixes) {
                        applicable.push(pred.clone());
                        used_indices.push(p_idx);
                    }
                }
                let on_expr = combine_conjuncts(applicable);
                let joined = self.pick_best_join(
                    current_plan.clone(),
                    cand_plan.clone(),
                    JoinKind::Inner,
                    on_expr,
                );
                let replace = match &best_candidate {
                    None => true,
                    Some(prev) => joined.cost().total < prev.cost().total,
                };
                if replace {
                    best_idx = idx;
                    best_candidate = Some(joined);
                    best_used_preds = used_indices;
                }
            }

            let (_, chosen_prefixes) = phys_rels.remove(best_idx);
            current_prefixes.extend(chosen_prefixes);
            // Remove consumed predicates in reverse order
            best_used_preds.sort_unstable();
            for p_idx in best_used_preds.into_iter().rev() {
                join_predicates.remove(p_idx);
            }
            if let Some(next_plan) = best_candidate {
                current_plan = next_plan;
            }
        }

        if let Some(rem) = combine_conjuncts(join_predicates) {
            let c = current_plan.cost();
            let sel = estimate_selectivity(&rem, None);
            current_plan = PhysicalPlan::Filter {
                input: Box::new(current_plan),
                predicate: rem,
                cost: EstimatedCost {
                    cpu: c.cpu + c.est_rows * self.config.cpu_tuple_cost,
                    io: c.io,
                    total: c.total + c.est_rows * self.config.cpu_tuple_cost,
                    est_rows: (c.est_rows * sel).max(1.0),
                },
            };
        }

        Ok(current_plan)
    }

    fn pick_best_join(
        &self,
        left: PhysicalPlan,
        right: PhysicalPlan,
        kind: JoinKind,
        on: Option<Expr>,
    ) -> PhysicalPlan {
        let lc = left.cost();
        let rc = right.cost();
        let sel = on
            .as_ref()
            .map(|e| estimate_selectivity(e, None))
            .unwrap_or(1.0);
        let est_rows = match kind {
            JoinKind::Inner => (lc.est_rows * rc.est_rows * sel).max(1.0),
            JoinKind::Left => (lc.est_rows * rc.est_rows * sel).max(lc.est_rows),
        };

        // Nested loop join cost
        let nlj_cpu = lc.cpu + rc.cpu + lc.est_rows * rc.est_rows * self.config.cpu_tuple_cost;
        let nlj_io = lc.io + rc.io;
        let nlj_cost = EstimatedCost {
            cpu: nlj_cpu,
            io: nlj_io,
            total: nlj_cpu + nlj_io,
            est_rows,
        };

        // Hash join if Inner or Left with equi-join key
        if let Some(ref on_expr) = on {
            let mut left_prefixes = HashSet::new();
            let mut right_prefixes = HashSet::new();
            collect_physical_prefixes(&left, &mut left_prefixes);
            collect_physical_prefixes(&right, &mut right_prefixes);

            let conjuncts = split_conjuncts(on_expr);
            for (idx, cond) in conjuncts.iter().enumerate() {
                if let Expr::Eq(l_expr, r_expr) = cond {
                    if let (Expr::Col(c1), Expr::Col(c2)) = (l_expr.as_ref(), r_expr.as_ref()) {
                        let (l_col, r_col) = if col_in_prefixes(c1, &left_prefixes)
                            && col_in_prefixes(c2, &right_prefixes)
                        {
                            (c1.clone(), c2.clone())
                        } else if col_in_prefixes(c2, &left_prefixes)
                            && col_in_prefixes(c1, &right_prefixes)
                        {
                            (c2.clone(), c1.clone())
                        } else {
                            continue;
                        };

                        let hj_cpu = lc.cpu
                            + rc.cpu
                            + rc.est_rows * self.config.hash_build_cost
                            + lc.est_rows * self.config.hash_probe_cost;
                        let hj_io = lc.io + rc.io;
                        let hj_cost = EstimatedCost {
                            cpu: hj_cpu,
                            io: hj_io,
                            total: hj_cpu + hj_io,
                            est_rows,
                        };
                        if hj_cost.total <= nlj_cost.total {
                            let residual: Vec<Expr> = conjuncts
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| *i != idx)
                                .map(|(_, e)| e.clone())
                                .collect();
                            return PhysicalPlan::HashJoin {
                                left: Box::new(left),
                                right: Box::new(right),
                                kind,
                                left_key: l_col,
                                right_key: r_col,
                                residual_on: combine_conjuncts(residual),
                                cost: hj_cost,
                            };
                        }
                    }
                }
            }
        }

        PhysicalPlan::NestedLoopJoin {
            left: Box::new(left),
            right: Box::new(right),
            kind,
            on,
            cost: nlj_cost,
        }
    }
}

fn collect_inner_join_inputs(
    plan: &LogicalPlan,
    relations: &mut Vec<LogicalPlan>,
    predicates: &mut Vec<Expr>,
) {
    if let LogicalPlan::Join {
        left,
        right,
        kind: JoinKind::Inner,
        on,
    } = plan
    {
        collect_inner_join_inputs(left, relations, predicates);
        collect_inner_join_inputs(right, relations, predicates);
        if let Some(expr) = on {
            predicates.extend(split_conjuncts(expr));
        }
    } else {
        relations.push(plan.clone());
    }
}

pub fn split_conjuncts(expr: &Expr) -> Vec<Expr> {
    match expr {
        Expr::And(l, r) => {
            let mut out = split_conjuncts(l);
            out.extend(split_conjuncts(r));
            out
        }
        other => vec![other.clone()],
    }
}

pub fn combine_conjuncts(mut exprs: Vec<Expr>) -> Option<Expr> {
    if exprs.is_empty() {
        return None;
    }
    let mut acc = exprs.remove(0);
    for e in exprs {
        acc = Expr::And(Box::new(acc), Box::new(e));
    }
    Some(acc)
}

fn extract_col_eq_lit(expr: &Expr) -> Option<(String, Value)> {
    match expr {
        Expr::Eq(l, r) => match (l.as_ref(), r.as_ref()) {
            (Expr::Col(c), Expr::Lit(v)) | (Expr::Lit(v), Expr::Col(c)) => {
                Some((c.clone(), v.clone()))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Estimate predicate selectivity in (0.0, 1.0].
pub fn estimate_selectivity(expr: &Expr, table_stats: Option<&TableStats>) -> f64 {
    match expr {
        Expr::Eq(l, r) => {
            if let Some((col, _)) = extract_col_eq_lit(expr) {
                let bare = col.split('.').next_back().unwrap_or(&col);
                if let Some(ts) = table_stats {
                    if let Some(cs) = ts.columns.get(bare) {
                        return ((1.0 - cs.null_frac) / cs.ndv.max(1.0)).clamp(0.0001, 1.0);
                    }
                }
                return 0.05;
            }
            let _ = (l, r);
            0.1
        }
        Expr::Neq(_, _) => 0.9,
        Expr::Lt(l, r) | Expr::Gt(l, r) => {
            if let (Expr::Col(col), Expr::Lit(Value::Int(v)))
            | (Expr::Lit(Value::Int(v)), Expr::Col(col)) = (l.as_ref(), r.as_ref())
            {
                let bare = col.split('.').next_back().unwrap_or(col);
                if let Some(ts) = table_stats {
                    if let Some(cs) = ts.columns.get(bare) {
                        if let (Some(min), Some(max)) = (cs.min_val, cs.max_val) {
                            if max > min {
                                let span = (max - min) as f64;
                                let clamped = (*v).clamp(min, max);
                                let frac = if matches!(expr, Expr::Lt(_, _)) {
                                    (clamped - min) as f64 / span
                                } else {
                                    (max - clamped) as f64 / span
                                };
                                return frac.clamp(0.01, 0.99);
                            }
                        }
                    }
                }
            }
            0.33
        }
        Expr::And(l, r) => {
            let s1 = estimate_selectivity(l, table_stats);
            let s2 = estimate_selectivity(r, table_stats);
            (s1 * s2).clamp(0.0001, 1.0)
        }
        Expr::Or(l, r) => {
            let s1 = estimate_selectivity(l, table_stats);
            let s2 = estimate_selectivity(r, table_stats);
            (s1 + s2 - s1 * s2).clamp(0.0001, 1.0)
        }
        Expr::Not(inner) => (1.0 - estimate_selectivity(inner, table_stats)).clamp(0.0001, 1.0),
        Expr::Lit(Value::Bool(true)) => 1.0,
        Expr::Lit(Value::Bool(false)) => 0.0001,
        Expr::Col(_) | Expr::Lit(_) => 0.5,
    }
}

fn collect_physical_prefixes(plan: &PhysicalPlan, out: &mut HashSet<String>) {
    match plan {
        PhysicalPlan::SeqScan { table, alias, .. }
        | PhysicalPlan::IndexScan { table, alias, .. } => {
            out.insert(alias.as_deref().unwrap_or(table).to_string());
        }
        PhysicalPlan::Filter { input, .. }
        | PhysicalPlan::Project { input, .. }
        | PhysicalPlan::HashAggregate { input, .. }
        | PhysicalPlan::Limit { input, .. } => collect_physical_prefixes(input, out),
        PhysicalPlan::NestedLoopJoin { left, right, .. }
        | PhysicalPlan::HashJoin { left, right, .. } => {
            collect_physical_prefixes(left, out);
            collect_physical_prefixes(right, out);
        }
    }
}

fn col_in_prefixes(col: &str, prefixes: &HashSet<String>) -> bool {
    if let Some((prefix, _)) = col.split_once('.') {
        prefixes.contains(prefix)
    } else {
        prefixes.len() <= 1
    }
}
