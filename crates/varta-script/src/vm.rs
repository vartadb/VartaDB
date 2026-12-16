use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;
use varta_types::Decimal;

use crate::ast::{BinOp, EffectKind, UnaryOp};
use crate::limits::CompilerLimits;
use crate::pir::{PirConst, PirModule, PirOp, PirTerm, RuntimeLimits};
use crate::types::{TyId, TypeKind, TypeTable, Value};
use crate::verifier::verify_pir_pure;

/// Cooperative cancellation token for bounded VartaScript execution.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Creates a new uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals cancellation.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Execution telemetry returned on completion or failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecutionStats {
    pub fuel_used: u64,
    pub peak_memory_bytes: usize,
    pub max_call_depth_reached: usize,
}

/// Classification of VartaScript runtime errors (`VS10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeErrorKind {
    /// Explicit `raise error(code, message)` (catchable in `PURE` routines).
    UserError { code: String, message: String },
    /// Noncatchable fuel budget exhaustion.
    FuelExhausted,
    /// Noncatchable live VM memory limit exceeded.
    MemoryLimitExceeded,
    /// Noncatchable call stack depth exceeded.
    CallDepthExceeded,
    /// Noncatchable loop iteration limit exceeded.
    LoopLimitExceeded,
    /// Noncatchable wall-clock deadline exceeded.
    DeadlineExceeded,
    /// Noncatchable cooperative cancellation.
    Cancelled,
    /// Noncatchable checked `Int` or `Decimal` overflow / invalid scale.
    ArithmeticOverflow,
    /// Noncatchable division or modulo by zero.
    DivisionByZero,
    /// Noncatchable out-of-bounds or negative `List` index.
    IndexOutOfBounds,
    /// Noncatchable `core.require(None)` missing value error.
    OptionMissing(String),
    /// Noncatchable `Text` byte limit exceeded.
    StringLimitExceeded,
    /// Noncatchable `List` length limit exceeded.
    ListLimitExceeded,
    /// Invalid entrypoint, argument mismatch, or unverified PIR.
    InvalidInvocation(String),
}

impl RuntimeErrorKind {
    /// Returns `true` if this error is catchable by `except UserError`.
    #[must_use]
    pub const fn is_catchable(&self) -> bool {
        matches!(self, Self::UserError { .. })
    }

    /// Stable `VS05xx` error code.
    #[must_use]
    pub const fn vs_code(&self) -> &'static str {
        match self {
            Self::UserError { .. } => "VS0500",
            Self::FuelExhausted => "VS0501",
            Self::MemoryLimitExceeded => "VS0502",
            Self::CallDepthExceeded => "VS0503",
            Self::LoopLimitExceeded => "VS0504",
            Self::DeadlineExceeded => "VS0505",
            Self::Cancelled => "VS0506",
            Self::ArithmeticOverflow => "VS0507",
            Self::DivisionByZero => "VS0508",
            Self::IndexOutOfBounds => "VS0509",
            Self::OptionMissing(_) => "VS0510",
            Self::StringLimitExceeded => "VS0511",
            Self::ListLimitExceeded => "VS0512",
            Self::InvalidInvocation(_) => "VS0513",
        }
    }
}

/// Sanitized runtime failure with execution statistics.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("[{code}] {message}", code = kind.vs_code(), message = self.display_message())]
pub struct RuntimeError {
    pub kind: RuntimeErrorKind,
    pub stats: ExecutionStats,
}

impl RuntimeError {
    fn display_message(&self) -> String {
        match &self.kind {
            RuntimeErrorKind::UserError { code, message } => {
                format!("UserError({code}): {message}")
            }
            RuntimeErrorKind::FuelExhausted => "execution fuel budget exhausted".to_string(),
            RuntimeErrorKind::MemoryLimitExceeded => "live VM memory limit exceeded".to_string(),
            RuntimeErrorKind::CallDepthExceeded => "call stack depth limit exceeded".to_string(),
            RuntimeErrorKind::LoopLimitExceeded => "loop iteration limit exceeded".to_string(),
            RuntimeErrorKind::DeadlineExceeded => "execution deadline exceeded".to_string(),
            RuntimeErrorKind::Cancelled => "execution cancelled".to_string(),
            RuntimeErrorKind::ArithmeticOverflow => "checked arithmetic overflow".to_string(),
            RuntimeErrorKind::DivisionByZero => "division or modulo by zero".to_string(),
            RuntimeErrorKind::IndexOutOfBounds => "list index out of bounds".to_string(),
            RuntimeErrorKind::OptionMissing(msg) => format!("required Option was None: {msg}"),
            RuntimeErrorKind::StringLimitExceeded => "Text byte limit exceeded".to_string(),
            RuntimeErrorKind::ListLimitExceeded => "List length limit exceeded".to_string(),
            RuntimeErrorKind::InvalidInvocation(msg) => msg.clone(),
        }
    }
}

/// Successful execution result with telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionOutput {
    pub value: Value,
    pub stats: ExecutionStats,
}

struct Frame {
    routine_idx: usize,
    block_idx: usize,
    op_idx: usize,
    slots: Vec<Option<Value>>,
    slot_sizes: Vec<usize>,
    loop_counts: HashMap<u32, u64>,
    return_dst: Option<usize>,
}

/// Executes a pure routine in a verified [`PirModule`] using the bounded iterative
/// stack-frame interpreter (`EP03-B`).
pub fn execute_pure(
    module: &PirModule,
    routine_name: &str,
    args: Vec<Value>,
    limits: &RuntimeLimits,
    cancel: Option<&CancelToken>,
) -> Result<ExecutionOutput, RuntimeError> {
    let mut stats = ExecutionStats::default();
    let fail = |kind: RuntimeErrorKind, stats: ExecutionStats| RuntimeError { kind, stats };

    if let Err(d) = verify_pir_pure(module, &CompilerLimits::default()) {
        return Err(fail(RuntimeErrorKind::InvalidInvocation(d.message), stats));
    }

    let Some(entry_idx) = module.routines.iter().position(|r| r.name == routine_name) else {
        return Err(fail(
            RuntimeErrorKind::InvalidInvocation(format!("undeclared routine '{routine_name}'")),
            stats,
        ));
    };
    let entry = &module.routines[entry_idx];
    if entry.declared_effect != EffectKind::Pure {
        return Err(fail(
            RuntimeErrorKind::InvalidInvocation(format!("routine '{routine_name}' is not PURE")),
            stats,
        ));
    }
    if args.len() != entry.param_count as usize {
        return Err(fail(
            RuntimeErrorKind::InvalidInvocation(format!(
                "routine '{routine_name}' expects {} arguments, got {}",
                entry.param_count,
                args.len()
            )),
            stats,
        ));
    }
    for (i, arg) in args.iter().enumerate() {
        if !value_matches_type(arg, entry.slots[i], &module.types) {
            return Err(fail(
                RuntimeErrorKind::InvalidInvocation(format!(
                    "argument {} type mismatch for routine '{routine_name}'",
                    i
                )),
                stats,
            ));
        }
    }

    let deadline = Instant::now() + Duration::from_millis(limits.max_deadline_ms);
    let mut live_bytes = 0usize;
    let mut frames: Vec<Frame> = Vec::new();

    // Push entry frame
    let mut entry_slots = vec![None; entry.slots.len()];
    let mut entry_sizes = vec![0usize; entry.slots.len()];
    for (i, val) in args.into_iter().enumerate() {
        let sz = val.deep_byte_size();
        live_bytes = live_bytes
            .checked_add(sz)
            .ok_or_else(|| fail(RuntimeErrorKind::MemoryLimitExceeded, stats))?;
        if live_bytes > limits.max_memory_bytes {
            return Err(fail(RuntimeErrorKind::MemoryLimitExceeded, stats));
        }
        entry_slots[i] = Some(val);
        entry_sizes[i] = sz;
    }
    stats.peak_memory_bytes = stats.peak_memory_bytes.max(live_bytes);
    if limits.max_call_depth == 0 {
        return Err(fail(RuntimeErrorKind::CallDepthExceeded, stats));
    }
    frames.push(Frame {
        routine_idx: entry_idx,
        block_idx: 0,
        op_idx: 0,
        slots: entry_slots,
        slot_sizes: entry_sizes,
        loop_counts: HashMap::new(),
        return_dst: None,
    });
    stats.max_call_depth_reached = 1;

    loop {
        if let Some(tok) = cancel {
            if tok.is_cancelled() {
                return Err(fail(RuntimeErrorKind::Cancelled, stats));
            }
        }
        if Instant::now() > deadline {
            return Err(fail(RuntimeErrorKind::DeadlineExceeded, stats));
        }

        // Charge 1 fuel per step (op or terminator)
        stats.fuel_used = stats.fuel_used.saturating_add(1);
        if stats.fuel_used > limits.max_fuel {
            return Err(fail(RuntimeErrorKind::FuelExhausted, stats));
        }

        let frame_idx = frames.len() - 1;
        let r_idx = frames[frame_idx].routine_idx;
        let b_idx = frames[frame_idx].block_idx;
        let o_idx = frames[frame_idx].op_idx;
        let block = &module.routines[r_idx].blocks[b_idx];

        if o_idx < block.ops.len() {
            frames[frame_idx].op_idx += 1;
            let op = &block.ops[o_idx];
            match exec_op(op, module, &mut frames, &mut live_bytes, &mut stats, limits) {
                Ok(()) => {}
                Err(kind) => return Err(fail(kind, stats)),
            }
        } else {
            let term = &block.term;
            match term {
                PirTerm::Jump(target) => {
                    frames[frame_idx].block_idx = target.0 as usize;
                    frames[frame_idx].op_idx = 0;
                }
                PirTerm::Branch { cond, yes, no } => {
                    let b = match get_slot(&frames[frame_idx], cond.0 as usize) {
                        Ok(Value::Bool(v)) => *v,
                        _ => {
                            return Err(fail(
                                RuntimeErrorKind::InvalidInvocation(
                                    "non-Bool branch condition".to_string(),
                                ),
                                stats,
                            ))
                        }
                    };
                    frames[frame_idx].block_idx = if b { yes.0 as usize } else { no.0 as usize };
                    frames[frame_idx].op_idx = 0;
                }
                PirTerm::Return(slot_opt) => {
                    let ret_val = match slot_opt {
                        Some(s) => match get_slot(&frames[frame_idx], s.0 as usize) {
                            Ok(v) => v.clone(),
                            Err(k) => return Err(fail(k, stats)),
                        },
                        None => Value::Unit,
                    };
                    if let Some(popped) = frames.pop() {
                        let reclaimed: usize = popped.slot_sizes.iter().sum();
                        live_bytes = live_bytes.saturating_sub(reclaimed);

                        if frames.is_empty() {
                            return Ok(ExecutionOutput {
                                value: ret_val,
                                stats,
                            });
                        }
                        if let Some(dst_slot) = popped.return_dst {
                            if let Some(caller) = frames.last_mut() {
                                if let Err(k) = set_slot(
                                    caller,
                                    dst_slot,
                                    ret_val,
                                    &mut live_bytes,
                                    &mut stats,
                                    limits,
                                ) {
                                    return Err(fail(k, stats));
                                }
                            }
                        }
                    }
                }
                PirTerm::Raise(ue_id) => {
                    let ue = &module.user_errors[ue_id.0 as usize];
                    let err_kind = RuntimeErrorKind::UserError {
                        code: ue.code.clone(),
                        message: ue.message.clone(),
                    };
                    if let Err(k) = unwind_user_error(
                        module,
                        &mut frames,
                        &mut live_bytes,
                        &mut stats,
                        limits,
                        err_kind,
                    ) {
                        return Err(fail(k, stats));
                    }
                }
            }
        }
    }
}

fn unwind_user_error(
    module: &PirModule,
    frames: &mut Vec<Frame>,
    live_bytes: &mut usize,
    stats: &mut ExecutionStats,
    limits: &RuntimeLimits,
    err_kind: RuntimeErrorKind,
) -> Result<(), RuntimeErrorKind> {
    let RuntimeErrorKind::UserError {
        ref code,
        ref message,
    } = err_kind
    else {
        return Err(err_kind);
    };

    while let Some(frame) = frames.last_mut() {
        let routine = &module.routines[frame.routine_idx];
        let cur_block = frame.block_idx as u32;
        if let Some(region) = routine
            .exception_regions
            .iter()
            .find(|er| er.try_blocks.iter().any(|tb| tb.0 == cur_block))
        {
            let err_val = Value::Error {
                code: code.clone(),
                message: message.clone(),
            };
            let err_slot = region.err_slot.0 as usize;
            let handler_block = region.handler_block.0 as usize;
            set_slot(frame, err_slot, err_val, live_bytes, stats, limits)?;
            frame.block_idx = handler_block;
            frame.op_idx = 0;
            return Ok(());
        }
        if let Some(popped) = frames.pop() {
            let reclaimed: usize = popped.slot_sizes.iter().sum();
            *live_bytes = live_bytes.saturating_sub(reclaimed);
        }
    }

    Err(err_kind)
}

fn get_slot(frame: &Frame, idx: usize) -> Result<&Value, RuntimeErrorKind> {
    frame
        .slots
        .get(idx)
        .and_then(|o| o.as_ref())
        .ok_or_else(|| RuntimeErrorKind::InvalidInvocation(format!("uninitialized slot {idx}")))
}

fn check_memory_headroom(
    frame: &Frame,
    dst: usize,
    add_bytes: usize,
    live_bytes: usize,
    limits: &RuntimeLimits,
) -> Result<(), RuntimeErrorKind> {
    let old_sz = frame.slot_sizes[dst];
    let next = live_bytes
        .saturating_sub(old_sz)
        .checked_add(add_bytes)
        .ok_or(RuntimeErrorKind::MemoryLimitExceeded)?;
    if next > limits.max_memory_bytes {
        return Err(RuntimeErrorKind::MemoryLimitExceeded);
    }
    Ok(())
}

fn set_slot(
    frame: &mut Frame,
    idx: usize,
    val: Value,
    live_bytes: &mut usize,
    stats: &mut ExecutionStats,
    limits: &RuntimeLimits,
) -> Result<(), RuntimeErrorKind> {
    let new_sz = val.deep_byte_size();
    let old_sz = frame.slot_sizes[idx];
    let next_live = live_bytes
        .saturating_sub(old_sz)
        .checked_add(new_sz)
        .ok_or(RuntimeErrorKind::MemoryLimitExceeded)?;
    if next_live > limits.max_memory_bytes {
        return Err(RuntimeErrorKind::MemoryLimitExceeded);
    }
    *live_bytes = next_live;
    stats.peak_memory_bytes = stats.peak_memory_bytes.max(next_live);
    frame.slots[idx] = Some(val);
    frame.slot_sizes[idx] = new_sz;
    Ok(())
}

fn exec_op(
    op: &PirOp,
    module: &PirModule,
    frames: &mut Vec<Frame>,
    live_bytes: &mut usize,
    stats: &mut ExecutionStats,
    limits: &RuntimeLimits,
) -> Result<(), RuntimeErrorKind> {
    let f_idx = frames.len() - 1;
    match op {
        PirOp::Const { dst, const_id } => {
            let c = &module.consts[const_id.0 as usize];
            if let PirConst::Text(s) = c {
                let est = std::mem::size_of::<Value>().saturating_add(s.len());
                check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
            }
            let val = match c {
                PirConst::Bool(b) => Value::Bool(*b),
                PirConst::Int(i) => Value::Int(*i),
                PirConst::Decimal(d) => Value::Decimal(*d),
                PirConst::Text(s) => Value::Text(s.clone()),
                PirConst::Unit => Value::Unit,
            };
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::Copy { dst, src } => {
            let src_ref = get_slot(&frames[f_idx], src.0 as usize)?;
            let est = src_ref.deep_byte_size();
            check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
            let val = src_ref.clone();
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::Unary { dst, op, operand } => {
            let val = match (op, get_slot(&frames[f_idx], operand.0 as usize)?) {
                (UnaryOp::Not, Value::Bool(b)) => Value::Bool(!b),
                (UnaryOp::Neg, Value::Int(i)) => {
                    let neg = i
                        .checked_neg()
                        .ok_or(RuntimeErrorKind::ArithmeticOverflow)?;
                    Value::Int(neg)
                }
                (UnaryOp::Neg, Value::Decimal(d)) => {
                    let neg_m = d
                        .mantissa()
                        .checked_neg()
                        .ok_or(RuntimeErrorKind::ArithmeticOverflow)?;
                    let dec = Decimal::new(neg_m, d.scale())
                        .map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
                    Value::Decimal(dec)
                }
                _ => {
                    return Err(RuntimeErrorKind::InvalidInvocation(
                        "invalid unary operand".to_string(),
                    ))
                }
            };
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::CheckedBin { dst, op, lhs, rhs } => {
            let l = get_slot(&frames[f_idx], lhs.0 as usize)?;
            let r = get_slot(&frames[f_idx], rhs.0 as usize)?;
            if *op == BinOp::Add {
                if let (Value::Text(a), Value::Text(b)) = (l, r) {
                    let total = a
                        .len()
                        .checked_add(b.len())
                        .ok_or(RuntimeErrorKind::StringLimitExceeded)?;
                    if total > limits.max_string_bytes {
                        return Err(RuntimeErrorKind::StringLimitExceeded);
                    }
                    let est = std::mem::size_of::<Value>().saturating_add(total);
                    check_memory_headroom(
                        &frames[f_idx],
                        dst.0 as usize,
                        est,
                        *live_bytes,
                        limits,
                    )?;
                }
            }
            let val = eval_bin(*op, l, r, limits)?;
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::MakeList { dst, items, .. } => {
            if items.len() > limits.max_list_len {
                return Err(RuntimeErrorKind::ListLimitExceeded);
            }
            let mut est = std::mem::size_of::<Value>()
                .saturating_add(items.len().saturating_mul(std::mem::size_of::<Value>()));
            for s in items {
                let item_ref = get_slot(&frames[f_idx], s.0 as usize)?;
                est = est.saturating_add(item_ref.deep_byte_size());
            }
            check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
            let mut vec = Vec::with_capacity(items.len());
            for s in items {
                vec.push(get_slot(&frames[f_idx], s.0 as usize)?.clone());
            }
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::List(vec),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::ListLen { dst, list } => {
            let Value::List(items) = get_slot(&frames[f_idx], list.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected List".into()));
            };
            let len =
                i64::try_from(items.len()).map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Int(len),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::ListGet { dst, list, index } => {
            let Value::List(items) = get_slot(&frames[f_idx], list.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected List".into()));
            };
            let Value::Int(idx) = get_slot(&frames[f_idx], index.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Int".into()));
            };
            if *idx < 0 {
                return Err(RuntimeErrorKind::IndexOutOfBounds);
            }
            let u = *idx as usize;
            let elem_ref = items.get(u).ok_or(RuntimeErrorKind::IndexOutOfBounds)?;
            let est = elem_ref.deep_byte_size();
            check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
            let elem = elem_ref.clone();
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                elem,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::TextLen { dst, text } => {
            let Value::Text(s) = get_slot(&frames[f_idx], text.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Text".into()));
            };
            let count = i64::try_from(s.chars().count())
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Int(count),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::Range { dst, start, stop } => {
            let Value::Int(s) = get_slot(&frames[f_idx], start.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Int".into()));
            };
            let Value::Int(e) = get_slot(&frames[f_idx], stop.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Int".into()));
            };
            let items = if *e <= *s {
                Vec::new()
            } else {
                let count = i128::from(*e) - i128::from(*s);
                if count > limits.max_list_len as i128 {
                    return Err(RuntimeErrorKind::ListLimitExceeded);
                }
                let n = count as usize;
                let est = std::mem::size_of::<Value>().saturating_add(
                    n.saturating_mul(2usize.saturating_mul(std::mem::size_of::<Value>())),
                );
                check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
                let mut v = Vec::with_capacity(n);
                for offset in 0..n {
                    v.push(Value::Int(*s + offset as i64));
                }
                v
            };
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::List(items),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::MakeRecord {
            dst,
            record_id,
            fields,
        } => {
            let mut est = std::mem::size_of::<Value>()
                .saturating_add(fields.len().saturating_mul(std::mem::size_of::<Value>()));
            for s in fields {
                est = est.saturating_add(get_slot(&frames[f_idx], s.0 as usize)?.deep_byte_size());
            }
            check_memory_headroom(&frames[f_idx], dst.0 as usize, est, *live_bytes, limits)?;
            let mut vals = Vec::with_capacity(fields.len());
            for s in fields {
                vals.push(get_slot(&frames[f_idx], s.0 as usize)?.clone());
            }
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Record {
                    type_id: *record_id,
                    fields: vals,
                },
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::FieldGet {
            dst,
            record,
            field_idx,
        } => {
            let Value::Record { fields, .. } = get_slot(&frames[f_idx], record.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation(
                    "expected Record".into(),
                ));
            };
            let val = fields[*field_idx as usize].clone();
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::ErrorField {
            dst,
            err,
            is_message,
        } => {
            let Value::Error { code, message } = get_slot(&frames[f_idx], err.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Error".into()));
            };
            let val = Value::Text(if *is_message {
                message.clone()
            } else {
                code.clone()
            });
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::OptionNone { dst, .. } => set_slot(
            &mut frames[f_idx],
            dst.0 as usize,
            Value::Option(None),
            live_bytes,
            stats,
            limits,
        ),
        PirOp::OptionSome { dst, val } => {
            let inner = get_slot(&frames[f_idx], val.0 as usize)?.clone();
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Option(Some(Box::new(inner))),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::OptionRequire { dst, opt, msg } => {
            let msg_text = match msg {
                Some(m_slot) => match get_slot(&frames[f_idx], m_slot.0 as usize)? {
                    Value::Text(s) => s.clone(),
                    _ => return Err(RuntimeErrorKind::InvalidInvocation("expected Text".into())),
                },
                None => "missing required Option value".to_string(),
            };
            let Value::Option(opt_val) = get_slot(&frames[f_idx], opt.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation(
                    "expected Option".into(),
                ));
            };
            let inner = opt_val
                .as_ref()
                .ok_or(RuntimeErrorKind::OptionMissing(msg_text))?
                .as_ref()
                .clone();
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                inner,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::OptionOrElse { dst, opt, default } => {
            let Value::Option(opt_val) = get_slot(&frames[f_idx], opt.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation(
                    "expected Option".into(),
                ));
            };
            let val = match opt_val {
                Some(inner) => inner.as_ref().clone(),
                None => get_slot(&frames[f_idx], default.0 as usize)?.clone(),
            };
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                val,
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::DecimalFromInt { dst, val } => {
            let Value::Int(i) = get_slot(&frames[f_idx], val.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Int".into()));
            };
            let dec = Decimal::new(i128::from(*i), 0)
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Decimal(dec),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::DecimalDivide {
            dst,
            lhs,
            rhs,
            scale,
            mode,
        } => {
            let Value::Decimal(a) = get_slot(&frames[f_idx], lhs.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation(
                    "expected Decimal".into(),
                ));
            };
            let Value::Decimal(b) = get_slot(&frames[f_idx], rhs.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation(
                    "expected Decimal".into(),
                ));
            };
            let Value::Int(sc) = get_slot(&frames[f_idx], scale.0 as usize)? else {
                return Err(RuntimeErrorKind::InvalidInvocation("expected Int".into()));
            };
            if b.mantissa() == 0 {
                return Err(RuntimeErrorKind::DivisionByZero);
            }
            let target_scale =
                u8::try_from(*sc).map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
            let res = a
                .checked_div(*b, target_scale, *mode)
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow)?;
            set_slot(
                &mut frames[f_idx],
                dst.0 as usize,
                Value::Decimal(res),
                live_bytes,
                stats,
                limits,
            )
        }
        PirOp::Call { dst, routine, args } => {
            if frames.len() >= limits.max_call_depth {
                return Err(RuntimeErrorKind::CallDepthExceeded);
            }
            let callee = &module.routines[routine.0 as usize];
            let mut total_arg_bytes = 0usize;
            for arg_slot in args {
                let sz = get_slot(&frames[f_idx], arg_slot.0 as usize)?.deep_byte_size();
                total_arg_bytes = total_arg_bytes
                    .checked_add(sz)
                    .ok_or(RuntimeErrorKind::MemoryLimitExceeded)?;
            }
            let next_live = live_bytes
                .checked_add(total_arg_bytes)
                .ok_or(RuntimeErrorKind::MemoryLimitExceeded)?;
            if next_live > limits.max_memory_bytes {
                return Err(RuntimeErrorKind::MemoryLimitExceeded);
            }
            let mut callee_slots = vec![None; callee.slots.len()];
            let mut callee_sizes = vec![0usize; callee.slots.len()];
            for (i, arg_slot) in args.iter().enumerate() {
                let val = get_slot(&frames[f_idx], arg_slot.0 as usize)?.clone();
                let sz = val.deep_byte_size();
                *live_bytes = live_bytes
                    .checked_add(sz)
                    .ok_or(RuntimeErrorKind::MemoryLimitExceeded)?;
                if *live_bytes > limits.max_memory_bytes {
                    return Err(RuntimeErrorKind::MemoryLimitExceeded);
                }
                callee_slots[i] = Some(val);
                callee_sizes[i] = sz;
            }
            stats.peak_memory_bytes = stats.peak_memory_bytes.max(*live_bytes);
            frames.push(Frame {
                routine_idx: routine.0 as usize,
                block_idx: 0,
                op_idx: 0,
                slots: callee_slots,
                slot_sizes: callee_sizes,
                loop_counts: HashMap::new(),
                return_dst: dst.map(|d| d.0 as usize),
            });
            stats.max_call_depth_reached = stats.max_call_depth_reached.max(frames.len());
            Ok(())
        }
        PirOp::FuelCheck => Ok(()),
        PirOp::LoopReset { loop_id } => {
            frames[f_idx].loop_counts.insert(loop_id.0, 0);
            Ok(())
        }
        PirOp::LoopTick { loop_id, limit } => {
            let count = frames[f_idx].loop_counts.entry(loop_id.0).or_insert(0);
            *count = count.saturating_add(1);
            let cap = (*limit).min(limits.max_loop_iterations);
            if *count > cap {
                return Err(RuntimeErrorKind::LoopLimitExceeded);
            }
            Ok(())
        }
        PirOp::Query { .. } => Err(RuntimeErrorKind::InvalidInvocation(
            "database Query op unsupported in EP03-B pure runtime".to_string(),
        )),
    }
}

fn eval_bin(
    op: BinOp,
    l: &Value,
    r: &Value,
    limits: &RuntimeLimits,
) -> Result<Value, RuntimeErrorKind> {
    match (l, r) {
        (Value::Int(a), Value::Int(b)) => match op {
            BinOp::Add => a
                .checked_add(*b)
                .map(Value::Int)
                .ok_or(RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Sub => a
                .checked_sub(*b)
                .map(Value::Int)
                .ok_or(RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Mul => a
                .checked_mul(*b)
                .map(Value::Int)
                .ok_or(RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Div => {
                if *b == 0 {
                    return Err(RuntimeErrorKind::DivisionByZero);
                }
                a.checked_div(*b)
                    .map(Value::Int)
                    .ok_or(RuntimeErrorKind::ArithmeticOverflow)
            }
            BinOp::Mod => {
                if *b == 0 {
                    return Err(RuntimeErrorKind::DivisionByZero);
                }
                a.checked_rem(*b)
                    .map(Value::Int)
                    .ok_or(RuntimeErrorKind::ArithmeticOverflow)
            }
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            BinOp::Lt => Ok(Value::Bool(a < b)),
            BinOp::LtEq => Ok(Value::Bool(a <= b)),
            BinOp::Gt => Ok(Value::Bool(a > b)),
            BinOp::GtEq => Ok(Value::Bool(a >= b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Int op".into())),
        },
        (Value::Decimal(a), Value::Decimal(b)) => match op {
            BinOp::Add => a
                .checked_add(*b)
                .map(Value::Decimal)
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Sub => a
                .checked_sub(*b)
                .map(Value::Decimal)
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Mul => a
                .checked_mul(*b)
                .map(Value::Decimal)
                .map_err(|_| RuntimeErrorKind::ArithmeticOverflow),
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            BinOp::Lt => Ok(Value::Bool(a < b)),
            BinOp::LtEq => Ok(Value::Bool(a <= b)),
            BinOp::Gt => Ok(Value::Bool(a > b)),
            BinOp::GtEq => Ok(Value::Bool(a >= b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Decimal op".into())),
        },
        (Value::Text(a), Value::Text(b)) => match op {
            BinOp::Add => {
                let total = a
                    .len()
                    .checked_add(b.len())
                    .ok_or(RuntimeErrorKind::StringLimitExceeded)?;
                if total > limits.max_string_bytes {
                    return Err(RuntimeErrorKind::StringLimitExceeded);
                }
                let mut out = String::with_capacity(total);
                out.push_str(a);
                out.push_str(b);
                Ok(Value::Text(out))
            }
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            BinOp::Lt => Ok(Value::Bool(a < b)),
            BinOp::LtEq => Ok(Value::Bool(a <= b)),
            BinOp::Gt => Ok(Value::Bool(a > b)),
            BinOp::GtEq => Ok(Value::Bool(a >= b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Text op".into())),
        },
        (Value::Bool(a), Value::Bool(b)) => match op {
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Bool op".into())),
        },
        (Value::Bytes(a), Value::Bytes(b)) => match op {
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Bytes op".into())),
        },
        (Value::Date(a), Value::Date(b)) => match op {
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            BinOp::Lt => Ok(Value::Bool(a < b)),
            BinOp::LtEq => Ok(Value::Bool(a <= b)),
            BinOp::Gt => Ok(Value::Bool(a > b)),
            BinOp::GtEq => Ok(Value::Bool(a >= b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Date op".into())),
        },
        (Value::Timestamp(a), Value::Timestamp(b)) => match op {
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            BinOp::Lt => Ok(Value::Bool(a < b)),
            BinOp::LtEq => Ok(Value::Bool(a <= b)),
            BinOp::Gt => Ok(Value::Bool(a > b)),
            BinOp::GtEq => Ok(Value::Bool(a >= b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation(
                "bad Timestamp op".into(),
            )),
        },
        (Value::Option(a), Value::Option(b)) => match op {
            BinOp::Eq => Ok(Value::Bool(a == b)),
            BinOp::NotEq => Ok(Value::Bool(a != b)),
            _ => Err(RuntimeErrorKind::InvalidInvocation("bad Option op".into())),
        },
        _ => Err(RuntimeErrorKind::InvalidInvocation(
            "operand type mismatch".into(),
        )),
    }
}

fn value_matches_type(val: &Value, ty: TyId, table: &TypeTable) -> bool {
    match (val, table.get(ty)) {
        (Value::Bool(_), Some(TypeKind::Bool))
        | (Value::Int(_), Some(TypeKind::Int))
        | (Value::Decimal(_), Some(TypeKind::Decimal))
        | (Value::Text(_), Some(TypeKind::Text))
        | (Value::Bytes(_), Some(TypeKind::Bytes))
        | (Value::Date(_), Some(TypeKind::Date))
        | (Value::Timestamp(_), Some(TypeKind::Timestamp))
        | (Value::Unit, Some(TypeKind::Unit))
        | (Value::Error { .. }, Some(TypeKind::Error)) => true,
        (Value::Option(None), Some(TypeKind::Option(_))) => true,
        (Value::Option(Some(inner)), Some(TypeKind::Option(inner_ty))) => {
            value_matches_type(inner, inner_ty, table)
        }
        (Value::List(items), Some(TypeKind::List(elem_ty))) => items
            .iter()
            .all(|it| value_matches_type(it, elem_ty, table)),
        (Value::Record { type_id, fields }, Some(TypeKind::Record(expected_id)))
            if *type_id == expected_id =>
        {
            let rec = &table.records[expected_id.0 as usize];
            fields.len() == rec.fields.len()
                && fields
                    .iter()
                    .zip(rec.fields.iter())
                    .all(|(v, (_, fty))| value_matches_type(v, *fty, table))
        }
        _ => false,
    }
}
