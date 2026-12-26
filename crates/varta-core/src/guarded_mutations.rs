//! Guarded mutations (`S07`, `ADR-0010`, `L19`–`L20`).
//!
//! Supports `change` intent registration, read-only redacted `preview` with
//! opaque server-issued preview IDs, distinct authenticated approval with
//! configurable separation of duties, and atomic one-use execution validated
//! against the serialized collection mutation epoch (`varta_txn`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::IsolationLevel;

use varta_ir::{statement_effect, IrEffect, IrQuery, IrStage, IrStatement, SemanticMode};
use varta_query::{
    execute_in_txn, plan_ir_statement, CancelToken, ExecutionLimits, Params, PhysicalPlan,
    QueryOutput,
};
use varta_security::{sha256_hex, Permission, Principal};
use varta_types::{Result, Value, VartaError};

use crate::{collect_ir_collections, parse_to_ir, Engine, QueryLanguage, RbacAuthorizer};

const MAX_PREVIEW_SAMPLE_ROWS: usize = 20;

/// Guard configuration attached to a [`GuardedMutationDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MutationGuard {
    pub max_affected: usize,
    pub require_preview: bool,
    pub require_approval: bool,
    pub separation_of_duties: bool,
    pub preview_ttl_ms: u64,
}

impl Default for MutationGuard {
    fn default() -> Self {
        Self {
            max_affected: 500,
            require_preview: true,
            require_approval: true,
            separation_of_duties: true,
            preview_ttl_ms: 300_000,
        }
    }
}

/// Immutable `(name, version)` guarded mutation intent definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedMutationDef {
    pub name: String,
    pub version: u32,
    pub language: QueryLanguage,
    pub body: String,
    pub guard: MutationGuard,
}

/// Redacted sample record included in a [`PreviewResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewDiffItem {
    pub id: String,
    pub redacted_doc: BTreeMap<String, Value>,
}

/// Bounded, redacted preview output returned by [`Engine::preview_guarded_mutation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewResult {
    pub preview_id: String,
    pub intent_name: String,
    pub intent_version: u32,
    pub collection: String,
    pub affected_count: usize,
    pub sample_diffs: Vec<PreviewDiffItem>,
    pub collection_epoch: u64,
    pub catalog_version: u64,
    pub expires_at_unix_ms: u64,
    pub requires_approval: bool,
}

/// Durable execution outcome returned by [`Engine::execute_guarded_mutation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedMutationOutcome {
    pub preview_id: String,
    pub intent_name: String,
    pub intent_version: u32,
    pub affected: usize,
    pub commit_seq: u64,
    pub replayed_idempotency: bool,
    pub audit_fingerprint: String,
}

#[derive(Debug, Clone)]
struct RegisteredIntent {
    def: GuardedMutationDef,
    ir: IrStatement,
    collection: String,
}

#[derive(Debug, Clone)]
struct PreviewRecord {
    intent_name: String,
    intent_version: u32,
    actor: String,
    tenant: String,
    collection: String,
    collection_epoch: u64,
    catalog_version: u64,
    params_digest: String,
    policy_digest: String,
    target_ids: Vec<String>,
    expires_at_unix_ms: u64,
    approved_by: Option<String>,
    consumed: bool,
    in_flight: bool,
    idempotency_key: Option<String>,
    outcome: Option<GuardedMutationOutcome>,
}

struct InFlightResetGuard<'a> {
    engine: &'a Engine,
    preview_id: &'a str,
    disarmed: bool,
}

impl Drop for InFlightResetGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            if let Ok(mut reg) = self.engine.inner.guarded_registry.lock() {
                if let Some(prv) = reg.previews.get_mut(self.preview_id) {
                    prv.in_flight = false;
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct GuardedMutationRegistry {
    intents: HashMap<(String, u32), RegisteredIntent>,
    previews: HashMap<String, PreviewRecord>,
    protected_collections: BTreeSet<String>,
}

impl GuardedMutationRegistry {
    pub fn set_collection_required(&mut self, collection: String, required: bool) {
        if required {
            self.protected_collections.insert(collection);
        } else {
            self.protected_collections.remove(&collection);
        }
    }

    pub fn is_collection_required(&self, collection: &str) -> bool {
        self.protected_collections.contains(collection)
    }

    pub fn register(&mut self, def: GuardedMutationDef, ir: IrStatement) -> Result<()> {
        if def.name.trim().is_empty() {
            return Err(VartaError::invalid_query(
                "guarded mutation name must not be empty",
            ));
        }
        if def.version == 0 {
            return Err(VartaError::invalid_query(
                "guarded mutation version must be >= 1",
            ));
        }
        if statement_effect(&ir) != IrEffect::Write
            || !matches!(ir, IrStatement::Update { .. } | IrStatement::Delete { .. })
        {
            return Err(VartaError::invalid_query(
                "guarded mutation intent must be an update or delete statement",
            ));
        }
        let colls = collect_ir_collections(&ir);
        let collection = colls.into_iter().next().ok_or_else(|| {
            VartaError::invalid_query("guarded mutation missing target collection")
        })?;
        let key = (def.name.clone(), def.version);
        if self.intents.contains_key(&key) {
            return Err(VartaError::already_exists(format!(
                "guarded mutation '{}@v{}' already exists",
                def.name, def.version
            )));
        }
        self.intents.insert(
            key,
            RegisteredIntent {
                def,
                ir,
                collection,
            },
        );
        Ok(())
    }

    fn get_intent(&self, name: &str, version: u32) -> Result<&RegisteredIntent> {
        self.intents
            .get(&(name.to_string(), version))
            .ok_or_else(|| {
                VartaError::not_found(format!("guarded mutation '{name}@v{version}' not found"))
            })
    }
}

fn parse_bool_str(raw: &str) -> Result<bool> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(VartaError::invalid_query(format!(
            "expected boolean true/false, got '{other}'"
        ))),
    }
}

/// Parses VartaQL §6 `change <name>:` guarded mutation syntax into a [`GuardedMutationDef`].
pub fn parse_vql_guarded_mutation(source: &str, version: u32) -> Result<GuardedMutationDef> {
    let mut lines = source.lines().peekable();
    let header = loop {
        match lines.next() {
            Some(l) if l.trim().is_empty() => continue,
            Some(l) => break l.trim(),
            None => {
                return Err(VartaError::invalid_query(
                    "empty guarded mutation definition",
                ))
            }
        }
    };
    let name = header
        .strip_prefix("change ")
        .and_then(|s| s.strip_suffix(':'))
        .ok_or_else(|| {
            VartaError::invalid_query("guarded mutation must start with 'change <name>:'")
        })?
        .trim()
        .to_string();

    enum Section {
        None,
        Target,
        Action,
        Guard,
    }
    let mut sec = Section::None;
    let mut target_lines = Vec::new();
    let mut action_lines = Vec::new();
    let mut guard = MutationGuard::default();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed {
            "target:" => sec = Section::Target,
            "action:" => sec = Section::Action,
            "guard:" => sec = Section::Guard,
            _ => match sec {
                Section::Target => target_lines.push(trimmed),
                Section::Action => action_lines.push(trimmed),
                Section::Guard => {
                    let (k, v) = trimmed.split_once('=').ok_or_else(|| {
                        VartaError::invalid_query(format!("invalid guard line '{trimmed}'"))
                    })?;
                    match k.trim() {
                        "max_affected" => {
                            guard.max_affected = v
                                .trim()
                                .parse::<usize>()
                                .map_err(|_| VartaError::invalid_query("invalid max_affected"))?;
                        }
                        "require_preview" => guard.require_preview = parse_bool_str(v)?,
                        "require_approval" => guard.require_approval = parse_bool_str(v)?,
                        "separation_of_duties" => guard.separation_of_duties = parse_bool_str(v)?,
                        "preview_ttl_ms" => {
                            guard.preview_ttl_ms = v
                                .trim()
                                .parse::<u64>()
                                .map_err(|_| VartaError::invalid_query("invalid preview_ttl_ms"))?;
                        }
                        other => {
                            return Err(VartaError::invalid_query(format!(
                                "unknown guard attribute '{other}'"
                            )));
                        }
                    }
                }
                Section::None => {
                    return Err(VartaError::invalid_query(format!(
                        "unexpected line outside target/action/guard: '{trimmed}'"
                    )));
                }
            },
        }
    }

    if target_lines.is_empty() || action_lines.is_empty() {
        return Err(VartaError::invalid_query(
            "guarded mutation requires both target: and action: sections",
        ));
    }

    let mut action_str = action_lines.join(" ");
    if let Some(inner) = action_str
        .strip_prefix("update(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let trimmed_inner = inner.trim();
        if !trimmed_inner.starts_with('{') && trimmed_inner.contains('=') {
            let mut pairs = Vec::new();
            for item in trimmed_inner.split(',') {
                let (k, v) = item.split_once('=').ok_or_else(|| {
                    VartaError::invalid_query("expected key = value inside update(...)")
                })?;
                pairs.push(format!(r#""{}": {}"#, k.trim(), v.trim()));
            }
            action_str = format!("update({{{}}})", pairs.join(", "));
        }
    }

    let body = format!("{}.{}", target_lines.join(" "), action_str);
    Ok(GuardedMutationDef {
        name,
        version,
        language: QueryLanguage::VartaQl,
        body,
        guard,
    })
}

fn params_digest(params: &Params) -> String {
    let mut buf = String::new();
    for (k, v) in params {
        buf.push_str(k);
        buf.push('=');
        buf.push_str(&format!("{v:?};"));
    }
    sha256_hex(buf.as_bytes())
}

fn target_read_ir(ir: &IrStatement) -> Result<IrStatement> {
    match ir {
        IrStatement::Update {
            collection,
            filter: Some(filter),
            sort,
            limit,
            ..
        }
        | IrStatement::Delete {
            collection,
            filter: Some(filter),
            sort,
            limit,
            ..
        } => {
            let mut stages = vec![IrStage::Filter(filter.clone())];
            if !sort.is_empty() {
                stages.push(IrStage::Sort(sort.clone()));
            }
            if let Some(lim) = limit {
                stages.push(IrStage::Limit(lim.clone()));
            }
            Ok(IrStatement::Query(IrQuery {
                ctes: Vec::new(),
                collection: collection.clone(),
                alias: None,
                mode: SemanticMode::VartaQl,
                stages,
                subqueries: Vec::new(),
                derived_from: None,
            }))
        }
        _ => Err(VartaError::invalid_query(
            "guarded mutation must be a filtered Update or Delete",
        )),
    }
}

impl Engine {
    /// Configures whether raw VartaQL/SQL `UPDATE`/`DELETE` mutations are blocked
    /// on `collection` unless executed via the guarded mutation workflow (`L20`).
    pub fn set_guarded_mutation_required(
        &self,
        principal: &Principal,
        collection: &str,
        required: bool,
    ) -> Result<()> {
        if !principal.has_permission(Permission::Admin, "*") {
            return Err(VartaError::forbidden(
                "configuring guarded mutation policy requires admin permission",
            ));
        }
        let mut reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        reg.set_collection_required(collection.to_string(), required);
        Ok(())
    }

    /// Returns `true` when direct `UPDATE`/`DELETE` is blocked on `collection`.
    pub fn is_guarded_mutation_required(&self, collection: &str) -> Result<bool> {
        let reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        Ok(reg.is_collection_required(collection))
    }

    /// Registers a guarded mutation intent without executing any writes (`Permission::Admin` required).
    pub fn register_guarded_mutation(
        &self,
        principal: &Principal,
        def: GuardedMutationDef,
    ) -> Result<()> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;
        if !principal.has_permission(Permission::Admin, "*") {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "guarded_register",
                Some(format!("{}@v{}", def.name, def.version)),
                "deny",
                &req_id,
                "forbidden",
            );
            return Err(VartaError::forbidden(
                "registering guarded mutations requires admin permission",
            ));
        }

        let ir = parse_to_ir(&def.body, def.language, &self.inner.config.vql_limits)?;
        let mut reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        let name = def.name.clone();
        let ver = def.version;
        reg.register(def, ir)?;
        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "guarded_register",
            Some(format!("{name}@v{ver}")),
            "allow",
            &req_id,
            "ok",
        );
        Ok(())
    }

    /// Evaluates a guarded mutation in read-only snapshot mode, producing a bounded,
    /// policy-redacted diff and an opaque server-issued preview ID (`S07`).
    pub fn preview_guarded_mutation(
        &self,
        principal: &Principal,
        name: &str,
        version: u32,
        params: &Params,
        now_unix_ms: u64,
    ) -> Result<PreviewResult> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;

        let (def, ir, collection) = {
            let reg = self
                .inner
                .guarded_registry
                .lock()
                .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
            let intent = reg.get_intent(name, version)?;
            (
                intent.def.clone(),
                intent.ir.clone(),
                intent.collection.clone(),
            )
        };

        // Check tenant isolation & RowFieldPolicy predicate rules on the mutation IR.
        let (_tenant_guard, _) = self.authorize_ir_and_acquire_tenant(principal, &ir, &req_id)?;
        if !principal.has_permission(Permission::Write, &collection)
            && !principal.has_permission(Permission::Admin, "*")
        {
            return Err(VartaError::forbidden(format!(
                "missing write permission on '{collection}' to preview guarded mutation"
            )));
        }

        let read_ir = target_read_ir(&ir)?;
        let (plan, catalog_version) = {
            let cat_guard = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let auth = RbacAuthorizer { principal };
            let plan = plan_ir_statement(
                &read_ir,
                &cat_guard,
                params,
                &self.inner.config.limits,
                &auth,
            )?;
            (plan, cat_guard.version())
        };

        let collection_epoch = self.inner.txn_mgr.collection_epoch(&collection)?;
        let tx = self.inner.txn_mgr.begin()?;
        let exec_limits = ExecutionLimits {
            max_result_rows: def.guard.max_affected.saturating_add(1),
            ..self.inner.config.exec_limits.clone()
        };
        let raw_out = execute_in_txn(&mut { tx }, &plan, &exec_limits, &CancelToken::new())?;

        let redacted_out =
            self.apply_row_field_policy_to_output(principal, Some(&collection), raw_out)?;
        let mut target_ids = Vec::new();
        let mut sample_diffs = Vec::new();
        if let QueryOutput::Rows { chunks, .. } = redacted_out {
            for chunk in chunks {
                for row in chunk {
                    let id = match row.get("_id") {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    target_ids.push(id.clone());
                    if sample_diffs.len() < MAX_PREVIEW_SAMPLE_ROWS {
                        sample_diffs.push(PreviewDiffItem {
                            id,
                            redacted_doc: row,
                        });
                    }
                }
            }
        }
        target_ids.sort();
        let affected_count = target_ids.len();
        if affected_count > def.guard.max_affected {
            return Err(VartaError::resource_limit(format!(
                "guarded mutation preview affected {affected_count} rows, exceeding max_affected ({})",
                def.guard.max_affected
            )));
        }

        let preview_id = format!("prv_{}", uuid::Uuid::new_v4());
        let expires_at_unix_ms = now_unix_ms.saturating_add(def.guard.preview_ttl_ms);
        let p_digest = params_digest(params);
        let policy_digest = self.policy_digest_for(&collection)?;

        let record = PreviewRecord {
            intent_name: name.to_string(),
            intent_version: version,
            actor: principal.username.clone(),
            tenant: actor_tenant.clone(),
            collection: collection.clone(),
            collection_epoch,
            catalog_version,
            params_digest: p_digest,
            policy_digest,
            target_ids,
            expires_at_unix_ms,
            approved_by: None,
            consumed: false,
            in_flight: false,
            idempotency_key: None,
            outcome: None,
        };

        let mut reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        reg.previews.insert(preview_id.clone(), record);

        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "guarded_preview",
            Some(format!("{name}@v{version}:{preview_id}")),
            "allow",
            &req_id,
            format!("affected={affected_count},epoch={collection_epoch}"),
        );

        Ok(PreviewResult {
            preview_id,
            intent_name: name.to_string(),
            intent_version: version,
            collection,
            affected_count,
            sample_diffs,
            collection_epoch,
            catalog_version,
            expires_at_unix_ms,
            requires_approval: def.guard.require_approval,
        })
    }

    /// Approves a previously issued guarded mutation preview (`S07`, `L20`).
    pub fn approve_guarded_mutation(
        &self,
        approver: &Principal,
        preview_id: &str,
        now_unix_ms: u64,
    ) -> Result<()> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (approver_tenant, _) = self.user_tenant_and_roles(approver)?;
        let is_global_admin = approver.has_permission(Permission::Admin, "*");
        if !is_global_admin && !approver.has_permission(Permission::Write, "*") {
            return Err(VartaError::forbidden(
                "approving guarded mutations requires admin or write-approver permission",
            ));
        }

        let mut reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        let (intent_name, intent_version, preview_actor, preview_tenant, expires_at, consumed) = {
            let prv = reg.previews.get(preview_id).ok_or_else(|| {
                VartaError::not_found(format!("preview '{preview_id}' not found"))
            })?;
            (
                prv.intent_name.clone(),
                prv.intent_version,
                prv.actor.clone(),
                prv.tenant.clone(),
                prv.expires_at_unix_ms,
                prv.consumed,
            )
        };
        let sep_of_duties = reg
            .get_intent(&intent_name, intent_version)?
            .def
            .guard
            .separation_of_duties;

        if consumed {
            return Err(VartaError::conflict(
                "preview token has already been consumed",
            ));
        }
        if now_unix_ms > expires_at {
            return Err(VartaError::deadline_exceeded("preview token has expired"));
        }
        if !is_global_admin && approver_tenant != preview_tenant {
            return Err(VartaError::forbidden(
                "cross-tenant approval of guarded mutation denied",
            ));
        }
        if sep_of_duties && approver.username == preview_actor {
            return Err(VartaError::forbidden(
                "separation of duties: preview creator cannot self-approve",
            ));
        }

        if let Some(prv) = reg.previews.get_mut(preview_id) {
            prv.approved_by = Some(approver.username.clone());
        }

        let _ = self.inner.chained_audit.append(
            &approver.username,
            &approver_tenant,
            "guarded_approve",
            Some(preview_id.to_string()),
            "allow",
            &req_id,
            "ok",
        );
        Ok(())
    }

    /// Executes a guarded mutation by opaque preview ID with atomic one-use consumption,
    /// serialized collection mutation epoch check (`L19`), and replay/expiry/tenant guards (`L20`).
    pub fn execute_guarded_mutation(
        &self,
        principal: &Principal,
        preview_id: &str,
        params: &Params,
        idempotency_key: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<GuardedMutationOutcome> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;

        let (intent, prv_snapshot) = {
            let mut reg = self
                .inner
                .guarded_registry
                .lock()
                .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
            let prv = reg
                .previews
                .get(preview_id)
                .ok_or_else(|| VartaError::not_found(format!("preview '{preview_id}' not found")))?
                .clone();

            // Idempotency lookup for already-consumed preview.
            if prv.consumed {
                if let (Some(stored_key), Some(req_key), Some(outcome)) =
                    (&prv.idempotency_key, idempotency_key, &prv.outcome)
                {
                    if stored_key == req_key && prv.actor == principal.username {
                        let mut replayed = outcome.clone();
                        replayed.replayed_idempotency = true;
                        return Ok(replayed);
                    }
                }
                return Err(VartaError::conflict(
                    "guarded mutation preview token already consumed (replay denied)",
                ));
            }
            if prv.in_flight {
                return Err(VartaError::conflict(
                    "guarded mutation execution already in progress for this preview",
                ));
            }
            if let Some(entry) = reg.previews.get_mut(preview_id) {
                entry.in_flight = true;
            }

            let intent = reg
                .get_intent(&prv.intent_name, prv.intent_version)?
                .clone();
            (intent, prv)
        };
        let mut in_flight_guard = InFlightResetGuard {
            engine: self,
            preview_id,
            disarmed: false,
        };

        // Reauthorize actor, tenant, expiry, approval, params/policy digests.
        if prv_snapshot.actor != principal.username {
            return Err(VartaError::forbidden(
                "preview token bound to a different principal",
            ));
        }
        if prv_snapshot.tenant != actor_tenant {
            return Err(VartaError::forbidden(
                "cross-tenant execution of guarded mutation denied",
            ));
        }
        if now_unix_ms > prv_snapshot.expires_at_unix_ms {
            return Err(VartaError::deadline_exceeded("preview token has expired"));
        }
        if intent.def.guard.require_approval && prv_snapshot.approved_by.is_none() {
            return Err(VartaError::forbidden(
                "guarded mutation requires approval before execution",
            ));
        }
        if params_digest(params) != prv_snapshot.params_digest {
            return Err(VartaError::invalid_query(
                "execution parameters do not match preview parameter digest",
            ));
        }
        if self.policy_digest_for(&prv_snapshot.collection)? != prv_snapshot.policy_digest {
            return Err(VartaError::conflict(
                "stale preview: collection policy changed since preview",
            ));
        }

        let (_tenant_guard, _) =
            self.authorize_ir_and_acquire_tenant(principal, &intent.ir, &req_id)?;

        // Plan mutation and verify catalog version hasn't changed.
        let plan: PhysicalPlan = {
            let cat_guard = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            if cat_guard.version() != prv_snapshot.catalog_version {
                return Err(VartaError::conflict(
                    "stale preview: catalog version changed since preview",
                ));
            }
            let auth = RbacAuthorizer { principal };
            plan_ir_statement(
                &intent.ir,
                &cat_guard,
                params,
                &self.inner.config.limits,
                &auth,
            )?
        };

        // Re-verify target IDs & arm Transaction with serialized collection epoch check (L19).
        let iso = if self.collections_have_active_rules(&collect_ir_collections(&intent.ir))? {
            IsolationLevel::Serializable
        } else {
            IsolationLevel::SnapshotIsolation
        };
        let mut tx = self.inner.txn_mgr.begin_with_isolation(iso)?;
        tx.require_collection_epoch(&prv_snapshot.collection, prv_snapshot.collection_epoch);
        if let Some(k) = idempotency_key {
            tx.set_request_id(k);
        }

        // Check current target IDs match preview snapshot before applying mutation.
        let read_ir = target_read_ir(&intent.ir)?;
        let read_plan = {
            let cat_guard = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let auth = RbacAuthorizer { principal };
            plan_ir_statement(
                &read_ir,
                &cat_guard,
                params,
                &self.inner.config.limits,
                &auth,
            )?
        };
        let current_rows = execute_in_txn(
            &mut tx,
            &read_plan,
            &ExecutionLimits::default(),
            &CancelToken::new(),
        )?;
        let mut current_ids = Vec::new();
        if let QueryOutput::Rows { chunks, .. } = current_rows {
            for chunk in chunks {
                for row in chunk {
                    if let Some(Value::String(id)) = row.get("_id") {
                        current_ids.push(id.clone());
                    }
                }
            }
        }
        current_ids.sort();
        if current_ids != prv_snapshot.target_ids {
            tx.rollback();
            return Err(VartaError::conflict(
                "stale preview: matching target rows changed since preview",
            ));
        }

        let exec_limits = ExecutionLimits {
            max_affected_rows: intent.def.guard.max_affected,
            ..self.inner.config.exec_limits.clone()
        };
        let out = execute_in_txn(&mut tx, &plan, &exec_limits, &CancelToken::new())?;
        let affected = match out {
            QueryOutput::Mutated { affected } => affected,
            _ => 0,
        };
        let _gate = self.checkpoint_write_read_guard()?;
        self.enforce_rules_before_commit(principal, &mut tx)?;
        let commit_seq = tx.commit()?;

        let audit_fingerprint = sha256_hex(
            format!(
                "{preview_id}|{}@v{}|{}|seq={commit_seq}|affected={affected}",
                prv_snapshot.intent_name, prv_snapshot.intent_version, principal.username
            )
            .as_bytes(),
        );
        let outcome = GuardedMutationOutcome {
            preview_id: preview_id.to_string(),
            intent_name: prv_snapshot.intent_name.clone(),
            intent_version: prv_snapshot.intent_version,
            affected,
            commit_seq,
            replayed_idempotency: false,
            audit_fingerprint: audit_fingerprint.clone(),
        };

        let mut reg = self
            .inner
            .guarded_registry
            .lock()
            .map_err(|_| VartaError::internal("guarded_registry lock poisoned"))?;
        if let Some(prv) = reg.previews.get_mut(preview_id) {
            prv.consumed = true;
            prv.in_flight = false;
            prv.idempotency_key = idempotency_key.map(ToString::to_string);
            prv.outcome = Some(outcome.clone());
        }
        in_flight_guard.disarmed = true;

        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "guarded_execute",
            Some(preview_id.to_string()),
            "allow",
            &req_id,
            &audit_fingerprint,
        );

        Ok(outcome)
    }

    fn policy_digest_for(&self, collection: &str) -> Result<String> {
        let policies = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?;
        let policy_json = match policies.get(collection) {
            Some(p) => {
                let persisted = varta_security::PersistedRowFieldPolicy::from(p);
                let bytes = serde_json::to_vec(&persisted)
                    .map_err(|e| VartaError::internal(format!("serialize policy digest: {e}")))?;
                Some(bytes)
            }
            None => None,
        };
        let mut input =
            Vec::with_capacity(collection.len() + 16 + policy_json.as_ref().map_or(0, Vec::len));
        input.extend_from_slice(collection.as_bytes());
        input.push(b':');
        match policy_json {
            Some(bytes) => {
                input.push(b'1');
                input.push(b':');
                input.extend_from_slice(&bytes);
            }
            None => input.push(b'0'),
        }
        Ok(sha256_hex(&input))
    }
}
