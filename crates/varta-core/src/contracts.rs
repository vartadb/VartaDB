//! Typed reusable query contracts (`S06`, `ADR-0009`).
//!
//! Contracts are immutable `(name, version)` query definitions registered through
//! an authorized administrative API. Invocation binds typed inputs, intersects
//! server/tenant/principal/contract policies (`L18`), invalidates stale plans on
//! catalog changes, enforces resource caps & cooperative deadlines, validates
//! output shapes before returning (`L21`), and records SHA-256 audit fingerprints.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use crate::{collect_ir_collections, IsolationLevel};

use varta_ir::{statement_effect, IrEffect, IrStatement};
use varta_query::{
    execute_in_txn_with_stats, plan_ir_statement, CancelToken, ExecutionLimits, Params,
    PhysicalPlan, QueryOutput,
};
use varta_security::{sha256_hex, Permission, Principal};
use varta_types::{FieldType, Result, Value, VartaError};

use crate::{parse_to_ir, Engine, QueryLanguage, RbacAuthorizer};

/// Declared access mode for a [`QueryContractDef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractAccess {
    ReadOnly,
    ReadWrite,
}

/// Typed schema specification for a contract parameter or output field.
///
/// Optional (`required: false`) and nullable (`nullable: true`) are distinct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractFieldSpec {
    pub field_type: FieldType,
    pub required: bool,
    pub nullable: bool,
}

impl ContractFieldSpec {
    /// Required, non-nullable field of `field_type`.
    #[must_use]
    pub const fn required(field_type: FieldType) -> Self {
        Self {
            field_type,
            required: true,
            nullable: false,
        }
    }

    /// Optional, non-nullable field of `field_type`.
    #[must_use]
    pub const fn optional(field_type: FieldType) -> Self {
        Self {
            field_type,
            required: false,
            nullable: false,
        }
    }

    /// Required, nullable field of `field_type`.
    #[must_use]
    pub const fn nullable(field_type: FieldType) -> Self {
        Self {
            field_type,
            required: true,
            nullable: true,
        }
    }
}

/// Delivery mode for typed query contracts (`L21`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContractDeliveryMode {
    /// Buffers / validates complete output conformance before releasing any rows.
    #[default]
    Strict,
    /// Opt-in chunked streaming: releases valid chunks early, terminating with `TerminalError`
    /// on any late error (`DeadlineExceeded`, `ResourceLimit`, `ContractViolation`).
    Provisional,
}

/// Chunked event emitted by [`Engine::execute_query_contract_provisional`] (`L21`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionalStreamEvent {
    Chunk(Vec<BTreeMap<String, Value>>),
    Complete {
        stats: ContractExecutionStats,
        audit_fingerprint: String,
    },
    TerminalError(VartaError),
}

/// Resource and access policy bounds intersected across server, tenant, principal, and contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyLimits {
    pub allow_write: bool,
    pub allow_spill: bool,
    pub max_rows: usize,
    pub max_scanned_rows: usize,
    pub timeout_ms: u64,
    pub max_memory_bytes: usize,
}

impl Default for PolicyLimits {
    fn default() -> Self {
        Self {
            allow_write: true,
            allow_spill: false,
            max_rows: 100_000,
            max_scanned_rows: 1_000_000,
            timeout_ms: 30_000,
            max_memory_bytes: 64 * 1024 * 1024,
        }
    }
}

impl PolicyLimits {
    /// Returns the strict intersection of `self` and `other`; permissions and caps never broaden (`L18`).
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        Self {
            allow_write: self.allow_write && other.allow_write,
            allow_spill: self.allow_spill && other.allow_spill,
            max_rows: self.max_rows.min(other.max_rows),
            max_scanned_rows: self.max_scanned_rows.min(other.max_scanned_rows),
            timeout_ms: self.timeout_ms.min(other.timeout_ms),
            max_memory_bytes: self.max_memory_bytes.min(other.max_memory_bytes),
        }
    }
}

/// Immutable definition of a typed reusable query contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryContractDef {
    pub name: String,
    pub version: u32,
    pub language: QueryLanguage,
    pub body: String,
    pub params_schema: BTreeMap<String, ContractFieldSpec>,
    pub output_schema: BTreeMap<String, ContractFieldSpec>,
    pub strict_output: bool,
    pub access: ContractAccess,
    pub limits: PolicyLimits,
}

/// Public metadata returned upon contract registration or listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredContractInfo {
    pub name: String,
    pub version: u32,
    pub language: QueryLanguage,
    pub effect: IrEffect,
    pub access: ContractAccess,
    pub limits: PolicyLimits,
}

/// Resource counters and invalidation metadata from a contract invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContractExecutionStats {
    pub scanned_rows: usize,
    pub returned_rows: usize,
    pub elapsed_ms: u64,
    pub estimated_memory_bytes: usize,
    pub catalog_version: u64,
    pub plan_revalidated: bool,
}

/// Complete outcome of executing a registered query contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractExecutionResult {
    pub output: QueryOutput,
    pub contract_name: String,
    pub contract_version: u32,
    pub effect: IrEffect,
    pub effective_policy: PolicyLimits,
    pub stats: ContractExecutionStats,
    pub audit_fingerprint: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RegisteredContract {
    pub def: QueryContractDef,
    pub ir: IrStatement,
    pub effect: IrEffect,
    pub compiled_catalog_version: u64,
    pub cached_plan: Option<PhysicalPlan>,
}

#[derive(Debug, Default)]
pub(crate) struct ContractRegistry {
    contracts: HashMap<(String, u32), RegisteredContract>,
    tenant_policies: HashMap<String, PolicyLimits>,
}

impl ContractRegistry {
    pub fn set_tenant_policy(&mut self, tenant_id: String, policy: PolicyLimits) {
        self.tenant_policies.insert(tenant_id, policy);
    }

    pub fn tenant_policy(&self, tenant_id: &str) -> Option<PolicyLimits> {
        self.tenant_policies.get(tenant_id).copied()
    }

    pub fn register(
        &mut self,
        def: QueryContractDef,
        ir: IrStatement,
        effect: IrEffect,
        catalog_version: u64,
    ) -> Result<RegisteredContractInfo> {
        if def.name.trim().is_empty() {
            return Err(VartaError::invalid_query("contract name must not be empty"));
        }
        if def.version == 0 {
            return Err(VartaError::invalid_query("contract version must be >= 1"));
        }
        validate_effect_against_access(effect, def.access)?;

        let key = (def.name.clone(), def.version);
        if self.contracts.contains_key(&key) {
            return Err(VartaError::already_exists(format!(
                "query contract '{}@v{}' already exists and is immutable",
                def.name, def.version
            )));
        }

        let info = RegisteredContractInfo {
            name: def.name.clone(),
            version: def.version,
            language: def.language,
            effect,
            access: def.access,
            limits: def.limits,
        };
        self.contracts.insert(
            key,
            RegisteredContract {
                def,
                ir,
                effect,
                compiled_catalog_version: catalog_version,
                cached_plan: None,
            },
        );
        Ok(info)
    }

    pub fn get(&self, name: &str, version: u32) -> Result<&RegisteredContract> {
        self.contracts
            .get(&(name.to_string(), version))
            .ok_or_else(|| {
                VartaError::not_found(format!("query contract '{name}@v{version}' not found"))
            })
    }

    pub fn get_mut(&mut self, name: &str, version: u32) -> Result<&mut RegisteredContract> {
        self.contracts
            .get_mut(&(name.to_string(), version))
            .ok_or_else(|| {
                VartaError::not_found(format!("query contract '{name}@v{version}' not found"))
            })
    }

    pub fn list(&self) -> Vec<RegisteredContractInfo> {
        let mut items: Vec<_> = self
            .contracts
            .values()
            .map(|c| RegisteredContractInfo {
                name: c.def.name.clone(),
                version: c.def.version,
                language: c.def.language,
                effect: c.effect,
                access: c.def.access,
                limits: c.def.limits,
            })
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name).then(a.version.cmp(&b.version)));
        items
    }
}

fn validate_effect_against_access(effect: IrEffect, access: ContractAccess) -> Result<()> {
    match (access, effect) {
        (ContractAccess::ReadOnly, IrEffect::Read) => Ok(()),
        (ContractAccess::ReadOnly, other) => Err(VartaError::forbidden(format!(
            "read_only contract cannot wrap {other:?} statement"
        ))),
        (ContractAccess::ReadWrite, IrEffect::Read | IrEffect::Write) => Ok(()),
        (ContractAccess::ReadWrite, other) => Err(VartaError::forbidden(format!(
            "contract cannot wrap {other:?} statement"
        ))),
    }
}

fn validate_value_against_spec(
    kind: &str,
    name: &str,
    val: Option<&Value>,
    spec: &ContractFieldSpec,
) -> Result<()> {
    match val {
        None => {
            if spec.required {
                return Err(VartaError::invalid_query(format!(
                    "missing required {kind} '{name}'"
                )));
            }
            Ok(())
        }
        Some(Value::Null) => {
            if !spec.nullable {
                return Err(VartaError::type_error(format!(
                    "{kind} '{name}' is not nullable"
                )));
            }
            Ok(())
        }
        Some(v) => {
            if v.field_type() != spec.field_type {
                return Err(VartaError::type_error(format!(
                    "{kind} '{name}' expects {:?}, got {:?}",
                    spec.field_type,
                    v.field_type()
                )));
            }
            Ok(())
        }
    }
}

fn validate_params(params: &Params, schema: &BTreeMap<String, ContractFieldSpec>) -> Result<()> {
    for key in params.keys() {
        if !schema.contains_key(key) {
            return Err(VartaError::invalid_query(format!(
                "undeclared contract parameter '{key}'"
            )));
        }
    }
    for (name, spec) in schema {
        validate_value_against_spec("parameter", name, params.get(name), spec)?;
    }
    Ok(())
}

fn validate_output_field(name: &str, val: Option<&Value>, spec: &ContractFieldSpec) -> Result<()> {
    match val {
        None => {
            if spec.required {
                return Err(VartaError::contract_violation(format!(
                    "missing required output field '{name}'"
                )));
            }
            Ok(())
        }
        Some(Value::Null) => {
            if !spec.nullable {
                return Err(VartaError::contract_violation(format!(
                    "output field '{name}' is not nullable"
                )));
            }
            Ok(())
        }
        Some(v) => {
            if v.field_type() != spec.field_type {
                return Err(VartaError::contract_violation(format!(
                    "output field '{name}' expects {:?}, got {:?}",
                    spec.field_type,
                    v.field_type()
                )));
            }
            Ok(())
        }
    }
}

fn validate_row_output(
    row: &BTreeMap<String, Value>,
    schema: &BTreeMap<String, ContractFieldSpec>,
    strict_output: bool,
) -> Result<()> {
    if schema.is_empty() && !strict_output {
        return Ok(());
    }
    if strict_output {
        for key in row.keys() {
            if !schema.contains_key(key) {
                return Err(VartaError::contract_violation(format!(
                    "unexpected output field '{key}' in strict contract"
                )));
            }
        }
    }
    for (name, spec) in schema {
        validate_output_field(name, row.get(name), spec)?;
    }
    Ok(())
}

fn validate_output(
    out: &QueryOutput,
    schema: &BTreeMap<String, ContractFieldSpec>,
    strict_output: bool,
) -> Result<()> {
    if schema.is_empty() && !strict_output {
        return Ok(());
    }
    if let QueryOutput::Rows { chunks, .. } = out {
        for chunk in chunks {
            for row in chunk {
                validate_row_output(row, schema, strict_output)?;
            }
        }
    }
    Ok(())
}

fn compute_audit_fingerprint(
    name: &str,
    version: u32,
    principal: &str,
    tenant: &str,
    params: &Params,
    effective: &PolicyLimits,
    catalog_version: u64,
) -> String {
    let mut buf = format!(
        "{name}@v{version}|{principal}|{tenant}|cat={catalog_version}|write={}|spill={}|rows={}|scan={}|ms={}|mem={}|",
        effective.allow_write,
        effective.allow_spill,
        effective.max_rows,
        effective.max_scanned_rows,
        effective.timeout_ms,
        effective.max_memory_bytes
    );
    for (k, v) in params {
        buf.push_str(k);
        buf.push('=');
        buf.push_str(&format!("{v:?};"));
    }
    sha256_hex(buf.as_bytes())
}

fn parse_field_type(raw: &str) -> Result<FieldType> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "string" | "str" | "text" => Ok(FieldType::String),
        "int" | "i64" | "integer" => Ok(FieldType::Int),
        "float" | "f64" | "double" => Ok(FieldType::Float),
        "decimal" | "dec" => Ok(FieldType::Decimal),
        "bool" | "boolean" => Ok(FieldType::Bool),
        "timestamp" | "ts" => Ok(FieldType::Timestamp),
        "bytes" | "blob" => Ok(FieldType::Bytes),
        "array" => Ok(FieldType::Array),
        "object" => Ok(FieldType::Object),
        other => Err(VartaError::invalid_query(format!(
            "unsupported contract type '{other}'"
        ))),
    }
}

fn parse_field_spec(raw: &str) -> Result<ContractFieldSpec> {
    let mut s = raw.trim();
    let mut required = true;
    let mut nullable = false;
    if let Some(stripped) = s.strip_prefix("optional ") {
        required = false;
        s = stripped.trim();
    }
    if let Some(stripped) = s.strip_suffix('?') {
        required = false;
        s = stripped.trim();
    }
    if let Some(stripped) = s.strip_suffix("| null") {
        nullable = true;
        s = stripped.trim();
    } else if let Some(stripped) = s.strip_suffix("|null") {
        nullable = true;
        s = stripped.trim();
    } else if let Some(stripped) = s.strip_prefix("nullable ") {
        nullable = true;
        s = stripped.trim();
    }
    let field_type = parse_field_type(s)?;
    Ok(ContractFieldSpec {
        field_type,
        required,
        nullable,
    })
}

fn parse_field_list(raw: &str) -> Result<BTreeMap<String, ContractFieldSpec>> {
    let mut map = BTreeMap::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(map);
    }
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, ty) = part.split_once(':').ok_or_else(|| {
            VartaError::invalid_query(format!("expected 'name: type' in '{part}'"))
        })?;
        let spec = parse_field_spec(ty)?;
        map.insert(name.trim().to_string(), spec);
    }
    Ok(map)
}

fn parse_duration_ms(raw: &str) -> Result<u64> {
    let s = raw.trim();
    if let Some(v) = s.strip_suffix("ms") {
        return v
            .trim()
            .parse::<u64>()
            .map_err(|_| VartaError::invalid_query(format!("invalid duration '{raw}'")));
    }
    if let Some(v) = s.strip_suffix('s') {
        return v
            .trim()
            .parse::<u64>()
            .map(|sec| sec.saturating_mul(1000))
            .map_err(|_| VartaError::invalid_query(format!("invalid duration '{raw}'")));
    }
    s.parse::<u64>()
        .map_err(|_| VartaError::invalid_query(format!("invalid duration '{raw}'")))
}

fn parse_memory_bytes(raw: &str) -> Result<usize> {
    let s = raw.trim();
    let (num_str, mult) = if let Some(v) = s.strip_suffix("GiB") {
        (v, 1024 * 1024 * 1024)
    } else if let Some(v) = s.strip_suffix("MiB") {
        (v, 1024 * 1024)
    } else if let Some(v) = s.strip_suffix("KiB") {
        (v, 1024)
    } else if let Some(v) = s.strip_suffix('B') {
        (v, 1)
    } else {
        (s, 1)
    };
    let n = num_str
        .trim()
        .parse::<usize>()
        .map_err(|_| VartaError::invalid_query(format!("invalid memory limit '{raw}'")))?;
    Ok(n.saturating_mul(mult))
}

/// Parses a VartaQL §6 typed query contract definition:
///
/// ```vql
/// query get_customers(min_age: int) -> List<{name: string, age: int}>:
///     contract:
///         access = read_only
///         timeout = 200ms
///         memory = 64MiB
///         max_rows = 1000
///     customers.where(age >= $min_age).take(100).select(name, age)
/// ```
pub fn parse_vql_contract_def(source: &str, version: u32) -> Result<QueryContractDef> {
    let mut lines = source.lines().peekable();
    let header = loop {
        match lines.next() {
            Some(l) if l.trim().is_empty() => continue,
            Some(l) => break l.trim(),
            None => return Err(VartaError::invalid_query("empty contract definition")),
        }
    };

    let rest = header
        .strip_prefix("query ")
        .ok_or_else(|| VartaError::invalid_query("contract must start with 'query <name>(...)'"))?
        .trim();
    let open_paren = rest
        .find('(')
        .ok_or_else(|| VartaError::invalid_query("missing '(' in contract signature"))?;
    let name = rest[..open_paren].trim().to_string();
    let close_paren = rest[open_paren..]
        .find(')')
        .map(|i| open_paren + i)
        .ok_or_else(|| VartaError::invalid_query("missing ')' in contract signature"))?;
    let params_schema = parse_field_list(&rest[open_paren + 1..close_paren])?;

    let after_paren = rest[close_paren + 1..].trim();
    let after_arrow = after_paren
        .strip_prefix("->")
        .ok_or_else(|| VartaError::invalid_query("missing '->' return type in contract"))?
        .trim();
    let ret_part = after_arrow
        .strip_suffix(':')
        .ok_or_else(|| VartaError::invalid_query("contract signature must end with ':'"))?
        .trim();
    let inner_list = ret_part
        .strip_prefix("List<")
        .and_then(|s| s.strip_suffix('>'))
        .ok_or_else(|| VartaError::invalid_query("contract return type must be List<{...}>"))?
        .trim();
    let inner_obj = inner_list
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| VartaError::invalid_query("contract return type must be List<{...}>"))?;
    let output_schema = parse_field_list(inner_obj)?;

    let mut access = ContractAccess::ReadOnly;
    let mut limits = PolicyLimits::default();
    let mut in_contract_block = false;
    let mut body_lines = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "contract:" {
            in_contract_block = true;
            continue;
        }
        if in_contract_block && trimmed.contains('=') && !trimmed.contains('.') {
            let (k, v) = trimmed
                .split_once('=')
                .ok_or_else(|| VartaError::invalid_query("invalid contract attribute"))?;
            let key = k.trim();
            let val = v.trim();
            match key {
                "access" => {
                    access = match val {
                        "read_only" => ContractAccess::ReadOnly,
                        "read_write" => ContractAccess::ReadWrite,
                        other => {
                            return Err(VartaError::invalid_query(format!(
                                "invalid contract access '{other}'"
                            )));
                        }
                    };
                }
                "timeout" => limits.timeout_ms = parse_duration_ms(val)?,
                "memory" => limits.max_memory_bytes = parse_memory_bytes(val)?,
                "max_rows" => {
                    limits.max_rows = val
                        .parse::<usize>()
                        .map_err(|_| VartaError::invalid_query("invalid max_rows"))?;
                }
                "max_scanned_rows" => {
                    limits.max_scanned_rows = val
                        .parse::<usize>()
                        .map_err(|_| VartaError::invalid_query("invalid max_scanned_rows"))?;
                }
                "spill" => {
                    limits.allow_spill = match val {
                        "true" => true,
                        "false" => false,
                        other => {
                            return Err(VartaError::invalid_query(format!(
                                "invalid spill boolean '{other}'"
                            )));
                        }
                    };
                }
                other => {
                    return Err(VartaError::invalid_query(format!(
                        "unknown contract attribute '{other}'"
                    )));
                }
            }
        } else {
            in_contract_block = false;
            body_lines.push(trimmed);
        }
    }

    if body_lines.is_empty() {
        return Err(VartaError::invalid_query("contract body must not be empty"));
    }
    limits.allow_write = matches!(access, ContractAccess::ReadWrite);

    Ok(QueryContractDef {
        name,
        version,
        language: QueryLanguage::VartaQl,
        body: body_lines.join(" "),
        params_schema,
        output_schema,
        strict_output: true,
        access,
        limits,
    })
}

impl Engine {
    /// Sets per-tenant query contract policy caps (`Permission::Admin` required).
    pub fn set_tenant_query_policy(
        &self,
        principal: &Principal,
        tenant_id: &str,
        policy: PolicyLimits,
    ) -> Result<()> {
        if !principal.has_permission(Permission::Admin, "*") {
            return Err(VartaError::forbidden(
                "setting tenant query policy requires admin permission",
            ));
        }
        let mut reg = self
            .inner
            .contract_registry
            .lock()
            .map_err(|_| VartaError::internal("contract_registry lock poisoned"))?;
        reg.set_tenant_policy(tenant_id.to_string(), policy);
        Ok(())
    }

    /// Registers an immutable versioned typed query contract (`Permission::Admin` required).
    pub fn register_query_contract(
        &self,
        principal: &Principal,
        def: QueryContractDef,
    ) -> Result<RegisteredContractInfo> {
        let req_id = uuid::Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;
        if !principal.has_permission(Permission::Admin, "*") {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "contract_register",
                Some(format!("{}@v{}", def.name, def.version)),
                "deny",
                &req_id,
                "forbidden",
            );
            return Err(VartaError::forbidden(
                "registering query contracts requires admin permission",
            ));
        }

        let ir = parse_to_ir(&def.body, def.language, &self.inner.config.vql_limits)?;
        let effect = statement_effect(&ir);
        let catalog_version = self
            .inner
            .catalog
            .lock()
            .map_err(|_| VartaError::internal("catalog lock poisoned"))?
            .version();

        let mut reg = self
            .inner
            .contract_registry
            .lock()
            .map_err(|_| VartaError::internal("contract_registry lock poisoned"))?;
        let info = reg.register(def, ir, effect, catalog_version)?;
        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "contract_register",
            Some(format!("{}@v{}", info.name, info.version)),
            "allow",
            &req_id,
            "ok",
        );
        Ok(info)
    }

    /// Lists all registered query contracts.
    pub fn list_query_contracts(&self) -> Result<Vec<RegisteredContractInfo>> {
        let reg = self
            .inner
            .contract_registry
            .lock()
            .map_err(|_| VartaError::internal("contract_registry lock poisoned"))?;
        Ok(reg.list())
    }

    /// Executes a registered typed query contract with full parameter/result validation,
    /// policy intersection (`L18`), catalog invalidation, resource caps, and audit fingerprinting (`S06`, `L21`).
    pub fn execute_query_contract(
        &self,
        principal: &Principal,
        name: &str,
        version: u32,
        params: &Params,
    ) -> Result<ContractExecutionResult> {
        let prepared = self.prepare_and_run_contract(principal, name, version, params)?;
        if let Err(e) = validate_output(
            &prepared.masked_out,
            &prepared.def.output_schema,
            prepared.def.strict_output,
        ) {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &prepared.actor_tenant,
                "contract_execute",
                Some(format!("{name}@v{version}")),
                "error",
                &prepared.req_id,
                format!("{:?}", e.code),
            );
            return Err(e);
        }

        let elapsed_ms = prepared.started.elapsed().as_millis() as u64;
        let _ = self.inner.chained_audit.append(
            &principal.username,
            &prepared.actor_tenant,
            "contract_execute",
            Some(format!("{name}@v{version}")),
            "allow",
            &prepared.req_id,
            &prepared.audit_fingerprint,
        );

        Ok(ContractExecutionResult {
            output: prepared.masked_out,
            contract_name: name.to_string(),
            contract_version: version,
            effect: prepared.effect,
            effective_policy: prepared.effective_policy,
            stats: ContractExecutionStats {
                scanned_rows: prepared.exec_stats.scanned_rows,
                returned_rows: prepared.exec_stats.returned_rows,
                elapsed_ms,
                estimated_memory_bytes: prepared.exec_stats.estimated_memory_bytes,
                catalog_version: prepared.current_cat_ver,
                plan_revalidated: prepared.plan_revalidated,
            },
            audit_fingerprint: prepared.audit_fingerprint,
        })
    }

    /// Executes a registered query contract in opt-in provisional streaming mode (`L21`).
    ///
    /// Releases validated chunks incrementally and guarantees a `TerminalError` event (never
    /// emitting `Complete`) whenever chunk validation, cooperative deadline, or limits fail.
    pub fn execute_query_contract_provisional(
        &self,
        principal: &Principal,
        name: &str,
        version: u32,
        params: &Params,
    ) -> Vec<ProvisionalStreamEvent> {
        let prepared = match self.prepare_and_run_contract(principal, name, version, params) {
            Ok(p) => p,
            Err(e) => return vec![ProvisionalStreamEvent::TerminalError(e)],
        };

        let mut events = Vec::new();
        if let QueryOutput::Rows { chunks, .. } = prepared.masked_out {
            for chunk in chunks {
                let elapsed = prepared.started.elapsed().as_millis() as u64;
                if elapsed > prepared.effective_policy.timeout_ms {
                    let err = VartaError::deadline_exceeded(format!(
                        "provisional stream '{name}@v{version}' exceeded timeout {}ms (elapsed {elapsed}ms)",
                        prepared.effective_policy.timeout_ms
                    ));
                    let _ = self.inner.chained_audit.append(
                        &principal.username,
                        &prepared.actor_tenant,
                        "contract_stream",
                        Some(format!("{name}@v{version}")),
                        "error",
                        &prepared.req_id,
                        format!("{:?}", err.code),
                    );
                    events.push(ProvisionalStreamEvent::TerminalError(err));
                    return events;
                }
                for row in &chunk {
                    if let Err(err) = validate_row_output(
                        row,
                        &prepared.def.output_schema,
                        prepared.def.strict_output,
                    ) {
                        let _ = self.inner.chained_audit.append(
                            &principal.username,
                            &prepared.actor_tenant,
                            "contract_stream",
                            Some(format!("{name}@v{version}")),
                            "error",
                            &prepared.req_id,
                            format!("{:?}", err.code),
                        );
                        events.push(ProvisionalStreamEvent::TerminalError(err));
                        return events;
                    }
                }
                events.push(ProvisionalStreamEvent::Chunk(chunk));
            }
        }

        let elapsed_ms = prepared.started.elapsed().as_millis() as u64;
        let _ = self.inner.chained_audit.append(
            &principal.username,
            &prepared.actor_tenant,
            "contract_stream",
            Some(format!("{name}@v{version}")),
            "allow",
            &prepared.req_id,
            &prepared.audit_fingerprint,
        );
        events.push(ProvisionalStreamEvent::Complete {
            stats: ContractExecutionStats {
                scanned_rows: prepared.exec_stats.scanned_rows,
                returned_rows: prepared.exec_stats.returned_rows,
                elapsed_ms,
                estimated_memory_bytes: prepared.exec_stats.estimated_memory_bytes,
                catalog_version: prepared.current_cat_ver,
                plan_revalidated: prepared.plan_revalidated,
            },
            audit_fingerprint: prepared.audit_fingerprint,
        });
        events
    }

    fn prepare_and_run_contract(
        &self,
        principal: &Principal,
        name: &str,
        version: u32,
        params: &Params,
    ) -> Result<PreparedContractRun> {
        let started = Instant::now();
        let req_id = uuid::Uuid::new_v4().to_string();
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;

        let (def, ir, effect, cached_plan_opt, compiled_cat_ver, tenant_policy_opt) = {
            let reg = self
                .inner
                .contract_registry
                .lock()
                .map_err(|_| VartaError::internal("contract_registry lock poisoned"))?;
            let entry = reg.get(name, version)?;
            (
                entry.def.clone(),
                entry.ir.clone(),
                entry.effect,
                entry.cached_plan.clone(),
                entry.compiled_catalog_version,
                reg.tenant_policy(&actor_tenant),
            )
        };

        // 1. Typed input parameter validation.
        validate_params(params, &def.params_schema)?;

        // 2. Policy intersection: server ∩ tenant ∩ principal ∩ contract (L18).
        let server_policy = PolicyLimits {
            allow_write: true,
            allow_spill: self.inner.config.exec_limits.spill_dir.is_some(),
            max_rows: self.inner.config.exec_limits.max_result_rows,
            max_scanned_rows: self
                .inner
                .config
                .exec_limits
                .max_scanned_rows
                .unwrap_or(1_000_000),
            timeout_ms: 30_000,
            max_memory_bytes: self
                .inner
                .config
                .exec_limits
                .max_memory_bytes
                .unwrap_or(self.inner.config.exec_limits.max_sort_memory_bytes),
        };
        let principal_allows_write = principal.has_permission(Permission::Admin, "*")
            || principal.has_permission(Permission::Write, "*");
        let principal_policy = PolicyLimits {
            allow_write: principal_allows_write,
            allow_spill: true,
            ..PolicyLimits::default()
        };
        let mut effective_policy = server_policy
            .intersect(principal_policy)
            .intersect(def.limits);
        if let Some(tp) = tenant_policy_opt {
            effective_policy = effective_policy.intersect(tp);
        }
        if matches!(def.access, ContractAccess::ReadOnly) {
            effective_policy.allow_write = false;
        }
        if matches!(effect, IrEffect::Write) && !effective_policy.allow_write {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "contract_execute",
                Some(format!("{name}@v{version}")),
                "deny",
                &req_id,
                "write_denied_by_policy",
            );
            return Err(VartaError::forbidden(
                "write operation denied by effective contract/tenant/principal policy",
            ));
        }

        // 3. Tenant isolation, guarded-mutation policy, RowFieldPolicy predicate check, and tenant concurrency slot.
        self.ensure_direct_mutation_allowed(&ir)?;
        let (_tenant_guard, primary_coll) =
            self.authorize_ir_and_acquire_tenant(principal, &ir, &req_id)?;

        // 4. Plan compilation with catalog version invalidation check.
        let (plan, current_cat_ver, plan_revalidated) = {
            let cat_guard = self
                .inner
                .catalog
                .lock()
                .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
            let current_ver = cat_guard.version();
            let auth = RbacAuthorizer { principal };
            let stale = cached_plan_opt.is_none() || current_ver != compiled_cat_ver;
            let plan =
                plan_ir_statement(&ir, &cat_guard, params, &self.inner.config.limits, &auth)?;
            (plan, current_ver, stale)
        };
        if plan_revalidated {
            if let Ok(mut reg) = self.inner.contract_registry.lock() {
                if let Ok(entry) = reg.get_mut(name, version) {
                    entry.compiled_catalog_version = current_cat_ver;
                    entry.cached_plan = Some(plan.clone());
                }
            }
        }

        // 5. Execute under intersected ExecutionLimits + cooperative deadline.
        let spill_dir = if effective_policy.allow_spill {
            self.inner.config.exec_limits.spill_dir.clone()
        } else {
            None
        };
        let exec_limits = ExecutionLimits {
            max_sort_memory_bytes: self
                .inner
                .config
                .exec_limits
                .max_sort_memory_bytes
                .min(effective_policy.max_memory_bytes),
            max_affected_rows: self
                .inner
                .config
                .exec_limits
                .max_affected_rows
                .min(effective_policy.max_rows),
            stream_chunk_size: self.inner.config.exec_limits.stream_chunk_size,
            max_result_rows: effective_policy.max_rows,
            spill_dir,
            max_scanned_rows: Some(effective_policy.max_scanned_rows),
            max_memory_bytes: Some(effective_policy.max_memory_bytes),
        };

        let cancel = CancelToken::new();
        if effective_policy.timeout_ms == 0 {
            cancel.cancel();
        }

        let iso = if self.collections_have_active_rules(&collect_ir_collections(&ir))? {
            IsolationLevel::Serializable
        } else {
            IsolationLevel::SnapshotIsolation
        };
        let mut tx = self.inner.txn_mgr.begin_with_isolation(iso)?;
        let exec_res = execute_in_txn_with_stats(&mut tx, &plan, &exec_limits, &cancel);
        let (raw_out, exec_stats) = match exec_res {
            Ok(pair) => {
                let elapsed = started.elapsed().as_millis() as u64;
                if elapsed > effective_policy.timeout_ms {
                    tx.rollback();
                    return Err(VartaError::deadline_exceeded(format!(
                        "contract '{name}@v{version}' exceeded timeout {}ms (elapsed {elapsed}ms)",
                        effective_policy.timeout_ms
                    )));
                }
                if matches!(pair.0, QueryOutput::Mutated { .. }) {
                    let _gate = self.checkpoint_write_read_guard()?;
                    self.enforce_rules_before_commit(principal, &mut tx)?;
                    tx.commit()?;
                } else {
                    tx.rollback();
                }
                pair
            }
            Err(e) => {
                tx.rollback();
                let _ = self.inner.chained_audit.append(
                    &principal.username,
                    &actor_tenant,
                    "contract_execute",
                    Some(format!("{name}@v{version}")),
                    "error",
                    &req_id,
                    format!("{:?}", e.code),
                );
                return Err(e);
            }
        };

        // 6. Apply row/field policy before strict/provisional contract validation.
        let masked_out =
            self.apply_row_field_policy_to_output(principal, primary_coll.as_deref(), raw_out)?;
        let audit_fingerprint = compute_audit_fingerprint(
            name,
            version,
            &principal.username,
            &actor_tenant,
            params,
            &effective_policy,
            current_cat_ver,
        );

        Ok(PreparedContractRun {
            started,
            req_id,
            actor_tenant,
            def,
            effect,
            effective_policy,
            current_cat_ver,
            plan_revalidated,
            exec_stats,
            masked_out,
            audit_fingerprint,
        })
    }
}

struct PreparedContractRun {
    started: Instant,
    req_id: String,
    actor_tenant: String,
    def: QueryContractDef,
    effect: IrEffect,
    effective_policy: PolicyLimits,
    current_cat_ver: u64,
    plan_revalidated: bool,
    exec_stats: varta_query::ExecutionStats,
    masked_out: QueryOutput,
    audit_fingerprint: String,
}
