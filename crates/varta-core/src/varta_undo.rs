//! TD03 VartaUndo — Selective Forward Compensating Transactions (`ADR-0021`).
//!
//! Operates strictly via forward compensating writes (`put`/`delete`) under
//! `IsolationLevel::Serializable`, enforcing `M15` SSI, `M9` FK/UNIQUE/CHECK,
//! `TD02` VartaRules, `S07` separation-of-duties approval, `M11` idempotency,
//! `RowFieldPolicy` masking, and `ChainedAuditLog` linkage. Never rewrites
//! historical audit logs or MVCC commit sequences.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;
use varta_security::{sha256_hex, Permission, Principal};
use varta_txn::{CommitSeq, IsolationLevel, UndoTargetRecord};
use varta_types::{Document, Result, Value, VartaError};

use crate::{eval_row_check, opaque_forbidden, Engine, Session};

const UNDO_PREVIEW_TTL_MS: u64 = 60_000;
const MAX_UNDO_PREVIEWS: usize = 256;
const MAX_UNDO_OUTCOMES: usize = 512;

/// Classification of the forward compensating operation for a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoOpKind {
    /// Target transaction updated an existing record -> forward `UPDATE` restoring prior image.
    RestoreUpdate,
    /// Target transaction deleted an existing record -> forward `INSERT` restoring prior image.
    RestoreInsert,
    /// Target transaction inserted a new record -> forward `DELETE` removing it.
    CompensateDelete,
}

/// Redacted preview of a single compensating record mutation (`ADR-0021`).
#[derive(Debug, Clone, PartialEq)]
pub struct UndoOpPreview {
    pub collection: String,
    pub record_id: String,
    pub op_kind: UndoOpKind,
    pub redacted_before: Option<BTreeMap<String, Value>>,
    pub redacted_after: Option<BTreeMap<String, Value>>,
}

/// Record-level version conflict detected between `target_seq` and current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoConflict {
    pub collection: String,
    pub record_id: String,
    pub target_seq: CommitSeq,
    pub current_latest_seq: CommitSeq,
    pub reason: String,
}

/// Read-only preview returned by `preview_undo` and bound to `state_digest`.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoPreview {
    pub undo_preview_id: String,
    pub target_seq: CommitSeq,
    pub branch: Option<String>,
    pub ops: Vec<UndoOpPreview>,
    pub conflicts: Vec<UndoConflict>,
    pub state_digest: String,
    pub expires_at_ms: u64,
    pub approved: bool,
}

/// Result of executing a selective compensating transaction (`TD03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub undo_preview_id: String,
    pub target_seq: CommitSeq,
    pub compensating_commit_seq: CommitSeq,
    pub affected: usize,
    pub audit_fingerprint: String,
    pub external_side_effects_notice: String,
}

#[derive(Debug, Clone)]
struct UndoPreviewState {
    requester: String,
    requester_tenant: String,
    target_seq: CommitSeq,
    branch: Option<String>,
    collections_filter: Option<Vec<String>>,
    collections: BTreeSet<String>,
    state_digest: String,
    expires_at_ms: u64,
    approved_by: Option<String>,
    in_flight: bool,
    consumed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct UndoRegistry {
    previews: HashMap<String, UndoPreviewState>,
    outcomes: HashMap<(String, String), UndoOutcome>,
}

fn classify_op(rec: &UndoTargetRecord) -> UndoOpKind {
    match (&rec.before_doc, &rec.after_doc) {
        (Some(_), Some(_)) => UndoOpKind::RestoreUpdate,
        (Some(_), None) => UndoOpKind::RestoreInsert,
        (None, _) => UndoOpKind::CompensateDelete,
    }
}

fn compute_state_digest(
    target_seq: CommitSeq,
    branch: Option<&str>,
    records: &[UndoTargetRecord],
) -> String {
    let mut buf = format!("seq={target_seq}|branch={}|", branch.unwrap_or("main"));
    for r in records {
        let before_k = r
            .before_doc
            .as_ref()
            .map_or_else(|| "NONE".to_string(), |d| format!("{d:?}"));
        let after_k = r
            .after_doc
            .as_ref()
            .map_or_else(|| "NONE".to_string(), |d| format!("{d:?}"));
        buf.push_str(&format!(
            "{}:{}:latest={}:b={}:a={}|",
            r.collection,
            r.id.as_str(),
            r.latest_seq,
            before_k,
            after_k
        ));
    }
    sha256_hex(buf.as_bytes())
}

fn redact_doc_fields(
    doc: Option<&Document>,
    policy: Option<&varta_security::RowFieldPolicy>,
    actor: &str,
    actor_roles: &BTreeSet<String>,
) -> Option<BTreeMap<String, Value>> {
    let d = doc?;
    let mut fields = d.fields.to_btree_map();
    if let Some(p) = policy {
        if !p.apply_to_row(&mut fields, actor, actor_roles) {
            return None;
        }
    }
    Some(fields)
}

impl Engine {
    fn authorize_undo_collections(
        &self,
        principal: &Principal,
        collections: &BTreeSet<String>,
        actor_tenant: &str,
        require_write: bool,
    ) -> Result<()> {
        let is_global_admin = principal.has_permission(Permission::Admin, "*");
        for coll in collections {
            principal.require(Permission::Read, coll)?;
            if require_write {
                principal.require(Permission::Write, coll)?;
            }
            if !is_global_admin {
                let coll_tenant = self.collection_tenant(coll)?;
                if coll_tenant != actor_tenant {
                    return Err(opaque_forbidden());
                }
            }
        }
        Ok(())
    }

    /// Creates a read-only, masked `UndoPreview` for `target_seq` (`TD03`, `ADR-0021`).
    pub fn preview_undo(
        &self,
        principal: &Principal,
        target_seq: CommitSeq,
        branch: Option<&str>,
        collections_filter: Option<&[String]>,
        now_ms: u64,
    ) -> Result<UndoPreview> {
        let req_id = Uuid::new_v4().to_string();
        let (actor_tenant, actor_roles) = self.user_tenant_and_roles(principal)?;
        let _tenant_guard = match self.inner.tenant_mgr.acquire_query_slot(&actor_tenant) {
            Ok(g) => Some(g),
            Err(e) if e.code == varta_types::ErrorCode::NotFound => None,
            Err(e) => return Err(e),
        };

        let records =
            self.inner
                .txn_mgr
                .inspect_commit_for_undo(target_seq, branch, collections_filter)?;

        let collections: BTreeSet<String> = records.iter().map(|r| r.collection.clone()).collect();
        if let Err(e) =
            self.authorize_undo_collections(principal, &collections, &actor_tenant, true)
        {
            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "undo_preview",
                Some(format!("seq={target_seq}")),
                "deny",
                &req_id,
                "forbidden",
            );
            return Err(e);
        }

        let policies = self
            .inner
            .row_policies
            .lock()
            .map_err(|_| VartaError::internal("row_policies lock poisoned"))?
            .clone();

        let mut ops = Vec::with_capacity(records.len());
        let mut conflicts = Vec::new();
        for rec in &records {
            let policy = policies.get(&rec.collection);
            ops.push(UndoOpPreview {
                collection: rec.collection.clone(),
                record_id: rec.id.as_str().to_string(),
                op_kind: classify_op(rec),
                redacted_before: redact_doc_fields(
                    rec.before_doc.as_ref(),
                    policy,
                    &principal.username,
                    &actor_roles,
                ),
                redacted_after: redact_doc_fields(
                    rec.after_doc.as_ref(),
                    policy,
                    &principal.username,
                    &actor_roles,
                ),
            });
            if rec.latest_seq > target_seq {
                conflicts.push(UndoConflict {
                    collection: rec.collection.clone(),
                    record_id: rec.id.as_str().to_string(),
                    target_seq,
                    current_latest_seq: rec.latest_seq,
                    reason: format!(
                        "record modified at seq {} after target_seq {}",
                        rec.latest_seq, target_seq
                    ),
                });
            }
        }

        let state_digest = compute_state_digest(target_seq, branch, &records);
        let undo_preview_id = format!("undo_prv_{}", Uuid::new_v4());
        let expires_at_ms = now_ms.saturating_add(UNDO_PREVIEW_TTL_MS);

        {
            let mut reg = self
                .inner
                .undo_registry
                .lock()
                .map_err(|_| VartaError::internal("undo_registry lock poisoned"))?;
            if reg.previews.len() >= MAX_UNDO_PREVIEWS {
                reg.previews
                    .retain(|_, v| !v.consumed && v.expires_at_ms >= now_ms);
                if reg.previews.len() >= MAX_UNDO_PREVIEWS {
                    if let Some(oldest_k) = reg.previews.keys().next().cloned() {
                        reg.previews.remove(&oldest_k);
                    }
                }
            }
            reg.previews.insert(
                undo_preview_id.clone(),
                UndoPreviewState {
                    requester: principal.username.clone(),
                    requester_tenant: actor_tenant.clone(),
                    target_seq,
                    branch: branch.map(str::to_string),
                    collections_filter: collections_filter.map(|s| s.to_vec()),
                    collections,
                    state_digest: state_digest.clone(),
                    expires_at_ms,
                    approved_by: None,
                    in_flight: false,
                    consumed: false,
                },
            );
        }

        let _ = self.inner.chained_audit.append(
            &principal.username,
            &actor_tenant,
            "undo_preview",
            Some(format!("seq={target_seq}|id={undo_preview_id}")),
            "allow",
            &req_id,
            if conflicts.is_empty() {
                "clean"
            } else {
                "conflicts_detected"
            },
        );

        Ok(UndoPreview {
            undo_preview_id,
            target_seq,
            branch: branch.map(str::to_string),
            ops,
            conflicts,
            state_digest,
            expires_at_ms,
            approved: false,
        })
    }

    /// Approves an `UndoPreview` enforcing `S07` separation of duties (`TD03`).
    pub fn approve_undo(
        &self,
        approver: &Principal,
        undo_preview_id: &str,
        now_ms: u64,
    ) -> Result<()> {
        let req_id = Uuid::new_v4().to_string();
        let (approver_tenant, _) = self.user_tenant_and_roles(approver)?;
        approver.require(Permission::Admin, "*")?;

        let target_seq = {
            let mut reg = self
                .inner
                .undo_registry
                .lock()
                .map_err(|_| VartaError::internal("undo_registry lock poisoned"))?;
            let state = reg.previews.get_mut(undo_preview_id).ok_or_else(|| {
                VartaError::not_found(format!("undo preview '{undo_preview_id}' not found"))
            })?;
            if state.consumed {
                return Err(VartaError::conflict(
                    "undo preview has already been consumed",
                ));
            }
            if now_ms > state.expires_at_ms {
                return Err(VartaError::deadline_exceeded("undo preview has expired"));
            }
            if state.requester == approver.username {
                return Err(VartaError::forbidden(
                    "separation of duties: requester cannot approve their own undo preview",
                ));
            }
            let is_global_admin = approver.has_permission(Permission::Admin, "*");
            if !is_global_admin && state.requester_tenant != approver_tenant {
                return Err(opaque_forbidden());
            }
            state.approved_by = Some(approver.username.clone());
            state.target_seq
        };

        let _ = self.inner.chained_audit.append(
            &approver.username,
            &approver_tenant,
            "undo_approve",
            Some(format!("seq={target_seq}|id={undo_preview_id}")),
            "allow",
            &req_id,
            "approved",
        );
        Ok(())
    }

    /// Atomically executes an approved `UndoPreview` via forward compensating writes
    /// under `IsolationLevel::Serializable` with `TD02` VartaRules enforcement (`ADR-0021`).
    pub fn execute_undo(
        &self,
        principal: &Principal,
        undo_preview_id: &str,
        request_id: &str,
        now_ms: u64,
    ) -> Result<UndoOutcome> {
        if request_id.trim().is_empty() {
            return Err(VartaError::invalid_query(
                "request_id is required for idempotent undo execution",
            ));
        }
        let (actor_tenant, _) = self.user_tenant_and_roles(principal)?;

        // Idempotency fast-path: return prior outcome for same actor + request_id,
        // rejecting mismatched undo_preview_id reuse.
        {
            let reg = self
                .inner
                .undo_registry
                .lock()
                .map_err(|_| VartaError::internal("undo_registry lock poisoned"))?;
            if let Some(prev) = reg
                .outcomes
                .get(&(principal.username.clone(), request_id.to_string()))
            {
                if prev.undo_preview_id != undo_preview_id {
                    return Err(VartaError::conflict(
                        "request_id already used for a different undo preview",
                    ));
                }
                return Ok(prev.clone());
            }
        }

        // Durable WAL idempotency check across restarts / crash after commit.
        if let Some(comp_seq) = self.lookup_request_id(request_id)? {
            return Ok(UndoOutcome {
                undo_preview_id: undo_preview_id.to_string(),
                target_seq: 0,
                compensating_commit_seq: comp_seq,
                affected: 0,
                audit_fingerprint: sha256_hex(
                    format!("durable-replay|{undo_preview_id}|{comp_seq}|{request_id}").as_bytes(),
                ),
                external_side_effects_notice:
                    "VartaUndo executes forward compensating writes only and does not automatically reverse external side effects."
                        .to_string(),
            });
        }

        let snapshot = {
            let mut reg = self
                .inner
                .undo_registry
                .lock()
                .map_err(|_| VartaError::internal("undo_registry lock poisoned"))?;
            let state = reg.previews.get_mut(undo_preview_id).ok_or_else(|| {
                VartaError::not_found(format!("undo preview '{undo_preview_id}' not found"))
            })?;
            if state.requester != principal.username {
                return Err(opaque_forbidden());
            }
            if state.consumed {
                return Err(VartaError::conflict(
                    "undo preview has already been consumed",
                ));
            }
            if state.in_flight {
                return Err(VartaError::conflict(
                    "undo preview execution already in progress",
                ));
            }
            if now_ms > state.expires_at_ms {
                return Err(VartaError::deadline_exceeded("undo preview has expired"));
            }
            if state.approved_by.is_none() {
                return Err(VartaError::forbidden(
                    "undo preview requires admin approval before execution",
                ));
            }
            state.in_flight = true;
            state.clone()
        };

        let clear_in_flight = || {
            if let Ok(mut reg) = self.inner.undo_registry.lock() {
                if let Some(st) = reg.previews.get_mut(undo_preview_id) {
                    st.in_flight = false;
                }
            }
        };

        let approver = snapshot.approved_by.as_ref().ok_or_else(|| {
            clear_in_flight();
            VartaError::forbidden("undo preview requires admin approval before execution")
        })?;

        let exec_result: Result<UndoOutcome> = (|| {
            let _tenant_guard = match self.inner.tenant_mgr.acquire_query_slot(&actor_tenant) {
                Ok(g) => Some(g),
                Err(e) if e.code == varta_types::ErrorCode::NotFound => None,
                Err(e) => return Err(e),
            };
            self.authorize_undo_collections(principal, &snapshot.collections, &actor_tenant, true)?;

            // Revalidate target records & state_digest to defeat preview-to-execution races.
            let records = self.inner.txn_mgr.inspect_commit_for_undo(
                snapshot.target_seq,
                snapshot.branch.as_deref(),
                snapshot.collections_filter.as_deref(),
            )?;
            let current_digest =
                compute_state_digest(snapshot.target_seq, snapshot.branch.as_deref(), &records);
            if current_digest != snapshot.state_digest {
                return Err(VartaError::conflict(
                    "stale undo preview: underlying record state changed since preview",
                ));
            }
            for rec in &records {
                if rec.latest_seq > snapshot.target_seq {
                    return Err(VartaError::conflict(format!(
                        "undo conflict on '{}.{}': record modified at seq {} after target_seq {}",
                        rec.collection,
                        rec.id.as_str(),
                        rec.latest_seq,
                        snapshot.target_seq
                    )));
                }
            }

            let mut tx = match snapshot.branch.as_deref() {
                Some(b) => self
                    .inner
                    .txn_mgr
                    .begin_on_branch(b, IsolationLevel::Serializable)?,
                None => self
                    .inner
                    .txn_mgr
                    .begin_with_isolation(IsolationLevel::Serializable)?,
            };
            tx.set_request_id(request_id.to_string());

            for rec in &records {
                if let Some(ref before_doc) = rec.before_doc {
                    // Re-validate schema & CHECK constraints on restored document.
                    {
                        let cat = self
                            .inner
                            .catalog
                            .lock()
                            .map_err(|_| VartaError::internal("catalog lock poisoned"))?;
                        let coll_def = cat.get_collection(&rec.collection)?;
                        let before_obj = before_doc.fields.to_btree_map();
                        if let Some(ref schema) = coll_def.schema {
                            schema.validate_document(before_doc)?;
                            for check_raw in &schema.check_expressions {
                                let ast = varta_sql::parse_sql_check_expr(
                                    check_raw,
                                    &self.inner.config.vql_limits,
                                )?;
                                let bound = varta_query::planner::bind_expr(
                                    &ast,
                                    &varta_query::Params::new(),
                                    &self.inner.config.limits,
                                )?;
                                if !eval_row_check(&before_obj, &bound)? {
                                    tx.rollback();
                                    return Err(VartaError::check_violation(
                                        varta_types::ErrorCode::ConstraintViolation,
                                        format!(
                                            "CHECK constraint violated during undo on '{}'",
                                            rec.collection
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                    if rec.after_doc.is_some() {
                        let mut patch = before_doc.fields.to_btree_map();
                        patch.remove("_id");
                        if let Err(e) = tx.update(&rec.collection, &rec.id, patch) {
                            tx.rollback();
                            return Err(e);
                        }
                    } else if let Err(e) = tx.insert(&rec.collection, before_doc.clone()) {
                        tx.rollback();
                        return Err(e);
                    }
                } else if let Err(e) = tx.delete(&rec.collection, &rec.id) {
                    tx.rollback();
                    return Err(e);
                }
            }

            let _gate = self.checkpoint_write_read_guard()?;
            // Enforce TD02 VartaRules atomically before commit (never bypass!).
            if let Err(e) = self.enforce_rules_before_commit(principal, &mut tx) {
                tx.rollback();
                return Err(e);
            }

            let commit_seq = tx.commit()?;
            let affected = records.len();
            let audit_fingerprint = sha256_hex(
            format!(
                "{undo_preview_id}|target={}|comp={commit_seq}|actor={}|approver={approver}|req={request_id}",
                snapshot.target_seq, principal.username
            )
            .as_bytes(),
        );
            let outcome = UndoOutcome {
            undo_preview_id: undo_preview_id.to_string(),
            target_seq: snapshot.target_seq,
            compensating_commit_seq: commit_seq,
            affected,
            audit_fingerprint,
            external_side_effects_notice:
                "VartaUndo executes forward compensating writes only and does not automatically reverse external side effects."
                    .to_string(),
        };

            {
                let mut reg = self
                    .inner
                    .undo_registry
                    .lock()
                    .map_err(|_| VartaError::internal("undo_registry lock poisoned"))?;
                if let Some(st) = reg.previews.get_mut(undo_preview_id) {
                    st.in_flight = false;
                    st.consumed = true;
                }
                if reg.outcomes.len() >= MAX_UNDO_OUTCOMES {
                    if let Some(oldest_k) = reg.outcomes.keys().next().cloned() {
                        reg.outcomes.remove(&oldest_k);
                    }
                }
                reg.outcomes.insert(
                    (principal.username.clone(), request_id.to_string()),
                    outcome.clone(),
                );
            }

            let _ = self.inner.chained_audit.append(
                &principal.username,
                &actor_tenant,
                "undo_execute",
                Some(format!(
                    "target_seq={}|comp_seq={commit_seq}|id={undo_preview_id}",
                    snapshot.target_seq
                )),
                "allow",
                request_id,
                &outcome.audit_fingerprint,
            );

            Ok(outcome)
        })();

        if exec_result.is_err() {
            clear_in_flight();
        }
        exec_result
    }
}

impl Session {
    /// Creates a read-only masked `UndoPreview` for `target_seq` (`TD03`).
    pub fn preview_undo(
        &self,
        target_seq: CommitSeq,
        branch: Option<&str>,
        collections_filter: Option<&[String]>,
        now_ms: u64,
    ) -> Result<UndoPreview> {
        let principal = self.ensure_valid()?;
        self.engine
            .preview_undo(&principal, target_seq, branch, collections_filter, now_ms)
    }

    /// Approves an `UndoPreview` with separation of duties (`TD03`).
    pub fn approve_undo(&self, undo_preview_id: &str, now_ms: u64) -> Result<()> {
        let principal = self.ensure_valid()?;
        self.engine
            .approve_undo(&principal, undo_preview_id, now_ms)
    }

    /// Executes an approved `UndoPreview` idempotently (`TD03`).
    pub fn execute_undo(
        &self,
        undo_preview_id: &str,
        request_id: &str,
        now_ms: u64,
    ) -> Result<UndoOutcome> {
        let principal = self.ensure_valid()?;
        self.engine
            .execute_undo(&principal, undo_preview_id, request_id, now_ms)
    }
}
