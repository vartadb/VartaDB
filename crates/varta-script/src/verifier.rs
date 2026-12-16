use std::collections::{HashSet, VecDeque};

use crate::ast::{BinOp, EffectKind, UnaryOp};
use crate::diag::{Diagnostic, DiagnosticCode, Span};
use crate::limits::CompilerLimits;
use crate::pir::{
    BlockId, PirBlock, PirModule, PirOp, PirRoutine, PirTerm, SlotId, PIR_FORMAT_VERSION,
};
use crate::types::{TyId, TypeKind, TypeTable};

/// Verifies a [`PirModule`] for structural, type, definite-init, effect, DAG,
/// loop/fuel, and `EP03-B` pure-execution invariants.
pub fn verify_pir_pure(module: &PirModule, limits: &CompilerLimits) -> Result<(), Diagnostic> {
    verify_pir_internal(module, limits, true)
}

/// Verifies structural, type, definite-init, effect, DAG, and loop/fuel invariants
/// without rejecting `READ`/`WRITE` or `Query` ops (for structural/fuzz checks).
pub fn verify_pir_structural(
    module: &PirModule,
    limits: &CompilerLimits,
) -> Result<(), Diagnostic> {
    verify_pir_internal(module, limits, false)
}

fn err(code: DiagnosticCode, msg: impl Into<String>) -> Diagnostic {
    Diagnostic::error(code, Span::default(), msg)
}

fn effect_rank(e: EffectKind) -> u8 {
    match e {
        EffectKind::Pure => 0,
        EffectKind::Read => 1,
        EffectKind::Write => 2,
    }
}

fn verify_pir_internal(
    module: &PirModule,
    limits: &CompilerLimits,
    pure_only: bool,
) -> Result<(), Diagnostic> {
    if module.version != PIR_FORMAT_VERSION {
        return Err(err(
            DiagnosticCode::VS0401,
            format!("unsupported PIR version {}", module.version),
        ));
    }
    if module.types.types.len() > limits.max_ast_nodes
        || module.types.records.len() > limits.max_ast_nodes
        || module.routines.len() > limits.max_ast_nodes
    {
        return Err(err(
            DiagnosticCode::VS0401,
            "PIR module exceeds compiler node limits",
        ));
    }

    // 1. Validate TypeTable (primitive prefix + valid indices + acyclic records)
    if module.types.types.len() < 9 {
        return Err(err(
            DiagnosticCode::VS0402,
            "PIR TypeTable missing primitive types",
        ));
    }
    for tk in &module.types.types {
        match tk {
            TypeKind::List(inner) | TypeKind::Option(inner) => {
                if module.types.get(*inner).is_none() {
                    return Err(err(
                        DiagnosticCode::VS0402,
                        "invalid inner TyId in TypeTable",
                    ));
                }
            }
            TypeKind::Record(rec_id) if module.types.records.get(rec_id.0 as usize).is_none() => {
                return Err(err(DiagnosticCode::VS0402, "invalid RecordId in TypeTable"));
            }
            _ => {}
        }
    }
    for rec in &module.types.records {
        for (_, fty) in &rec.fields {
            if module.types.get(*fty).is_none() {
                return Err(err(
                    DiagnosticCode::VS0402,
                    format!("invalid field type in record '{}'", rec.name),
                ));
            }
        }
    }
    check_record_cycles(&module.types)?;

    // 2. Validate UserError metadata
    for ue in &module.user_errors {
        if ue.code.is_empty()
            || ue.code.len() > 64
            || !ue
                .code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(err(DiagnosticCode::VS0210, "invalid UserError code in PIR"));
        }
        if ue.message.len() > 256 || ue.message.bytes().any(|b| b == 0) {
            return Err(err(
                DiagnosticCode::VS0210,
                "invalid UserError message in PIR",
            ));
        }
    }

    // 3. Validate unique routine names & per-routine invariants
    let mut routine_names = HashSet::new();
    for (idx, r) in module.routines.iter().enumerate() {
        if !routine_names.insert(r.name.as_str()) {
            return Err(err(
                DiagnosticCode::VS0201,
                format!("duplicate routine '{}' in PIR", r.name),
            ));
        }
        if pure_only && r.declared_effect != EffectKind::Pure {
            return Err(err(
                DiagnosticCode::VS0304,
                format!(
                    "non-PURE routine '{}' is unsupported in EP03-B pure runtime",
                    r.name
                ),
            ));
        }
        verify_routine(module, r, idx, pure_only)?;
    }

    // 4. Acyclic call DAG (iterative DFS)
    check_call_dag(&module.routines)?;

    Ok(())
}

fn check_record_cycles(types: &TypeTable) -> Result<(), Diagnostic> {
    let n = types.records.len();
    // 0 = unvisited, 1 = visiting, 2 = done
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        // Iterative DFS: (record_idx, field_cursor)
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((rec_idx, cursor)) = stack.pop() {
            let fields = &types.records[rec_idx].fields;
            if cursor < fields.len() {
                stack.push((rec_idx, cursor + 1));
                // Unwrap List/Option to find any RecordId reference
                let mut ty = fields[cursor].1;
                let mut steps = 0usize;
                loop {
                    steps += 1;
                    if steps > types.types.len() + 1 {
                        return Err(err(DiagnosticCode::VS0402, "cyclic TypeKind in TypeTable"));
                    }
                    match types.get(ty) {
                        Some(TypeKind::List(inner) | TypeKind::Option(inner)) => ty = inner,
                        Some(TypeKind::Record(dep_id)) => {
                            let dep = dep_id.0 as usize;
                            if state[dep] == 1 {
                                return Err(err(
                                    DiagnosticCode::VS0203,
                                    "recursive record type cycle is disallowed",
                                ));
                            }
                            if state[dep] == 0 {
                                state[dep] = 1;
                                stack.push((dep, 0));
                            }
                            break;
                        }
                        _ => break,
                    }
                }
            } else {
                state[rec_idx] = 2;
            }
        }
    }
    Ok(())
}

fn check_call_dag(routines: &[PirRoutine]) -> Result<(), Diagnostic> {
    let n = routines.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, r) in routines.iter().enumerate() {
        for b in &r.blocks {
            for op in &b.ops {
                if let PirOp::Call { routine, .. } = op {
                    adj[i].push(routine.0 as usize);
                }
            }
        }
    }
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((u, cursor)) = stack.pop() {
            if cursor < adj[u].len() {
                let v = adj[u][cursor];
                stack.push((u, cursor + 1));
                let Some(&st) = state.get(v) else {
                    return Err(err(DiagnosticCode::VS0402, "Call RoutineId out of bounds"));
                };
                if st == 1 {
                    return Err(err(
                        DiagnosticCode::VS0302,
                        "direct or indirect recursion is disallowed",
                    ));
                }
                if st == 0 {
                    state[v] = 1;
                    stack.push((v, 0));
                }
            } else {
                state[u] = 2;
            }
        }
    }
    Ok(())
}

fn verify_routine(
    module: &PirModule,
    r: &PirRoutine,
    _routine_idx: usize,
    pure_only: bool,
) -> Result<(), Diagnostic> {
    if module.types.get(r.return_type).is_none() {
        return Err(err(DiagnosticCode::VS0402, "invalid routine return_type"));
    }
    if (r.param_count as usize) > r.slots.len() {
        return Err(err(
            DiagnosticCode::VS0402,
            "param_count exceeds routine slot count",
        ));
    }
    for s_ty in &r.slots {
        if module.types.get(*s_ty).is_none() {
            return Err(err(DiagnosticCode::VS0402, "invalid slot TyId in routine"));
        }
    }
    if r.blocks.is_empty() {
        return Err(err(
            DiagnosticCode::VS0402,
            "routine must have at least one basic block",
        ));
    }
    if effect_rank(r.inferred_effect) > effect_rank(r.declared_effect) {
        return Err(err(
            DiagnosticCode::VS0301,
            "routine inferred effect exceeds declared effect",
        ));
    }

    // Exception regions: PURE only
    if !r.exception_regions.is_empty() && r.declared_effect != EffectKind::Pure {
        return Err(err(
            DiagnosticCode::VS0405,
            "exception regions are permitted only in PURE routines",
        ));
    }
    for er in &r.exception_regions {
        if (er.handler_block.0 as usize) >= r.blocks.len() {
            return Err(err(
                DiagnosticCode::VS0402,
                "exception handler_block out of bounds",
            ));
        }
        let err_ty = slot_ty(r, er.err_slot)?;
        if err_ty != TypeTable::ERROR {
            return Err(err(
                DiagnosticCode::VS0403,
                "exception handler err_slot must have type Error",
            ));
        }
        for tb in &er.try_blocks {
            if (tb.0 as usize) >= r.blocks.len() {
                return Err(err(
                    DiagnosticCode::VS0402,
                    "exception region try_block out of bounds",
                ));
            }
        }
    }

    // Type-check every reachable block, op, and terminator
    let reachable = compute_reachable_blocks(r);
    for (idx, block) in r.blocks.iter().enumerate() {
        if reachable[idx] {
            verify_block_types(module, r, block, pure_only)?;
        }
    }

    // Definite initialization across reachable CFG
    verify_definite_init(r, &reachable)?;

    // Loop / Fuel edge safety on all reachable cycles
    verify_loop_fuel_cycles(&r.blocks, &reachable)?;

    Ok(())
}

fn slot_ty(r: &PirRoutine, slot: SlotId) -> Result<TyId, Diagnostic> {
    r.slots
        .get(slot.0 as usize)
        .copied()
        .ok_or_else(|| err(DiagnosticCode::VS0402, "slot index out of bounds"))
}

fn check_block_id(r: &PirRoutine, b: BlockId) -> Result<(), Diagnostic> {
    if (b.0 as usize) < r.blocks.len() {
        Ok(())
    } else {
        Err(err(DiagnosticCode::VS0402, "block target out of bounds"))
    }
}

fn verify_block_types(
    module: &PirModule,
    r: &PirRoutine,
    block: &PirBlock,
    pure_only: bool,
) -> Result<(), Diagnostic> {
    for op in &block.ops {
        match op {
            PirOp::Const { dst, const_id } => {
                let c = module
                    .consts
                    .get(const_id.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "ConstId out of bounds"))?;
                if slot_ty(r, *dst)? != c.ty() {
                    return Err(err(DiagnosticCode::VS0403, "Const dst slot type mismatch"));
                }
            }
            PirOp::Copy { dst, src } => {
                if slot_ty(r, *dst)? != slot_ty(r, *src)? {
                    return Err(err(DiagnosticCode::VS0403, "Copy slot type mismatch"));
                }
            }
            PirOp::Unary { dst, op, operand } => {
                let dty = slot_ty(r, *dst)?;
                let oty = slot_ty(r, *operand)?;
                match op {
                    UnaryOp::Not => {
                        if oty != TypeTable::BOOL || dty != TypeTable::BOOL {
                            return Err(err(DiagnosticCode::VS0403, "Unary Not requires Bool"));
                        }
                    }
                    UnaryOp::Neg => {
                        if (oty != TypeTable::INT && oty != TypeTable::DECIMAL) || dty != oty {
                            return Err(err(
                                DiagnosticCode::VS0403,
                                "Unary Neg requires Int or Decimal",
                            ));
                        }
                    }
                }
            }
            PirOp::CheckedBin { dst, op, lhs, rhs } => {
                let dty = slot_ty(r, *dst)?;
                let lty = slot_ty(r, *lhs)?;
                let rty = slot_ty(r, *rhs)?;
                if lty != rty {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "CheckedBin lhs/rhs types must match",
                    ));
                }
                match op {
                    BinOp::And | BinOp::Or => {
                        if lty != TypeTable::BOOL || dty != TypeTable::BOOL {
                            return Err(err(DiagnosticCode::VS0403, "logical op requires Bool"));
                        }
                    }
                    BinOp::Eq | BinOp::NotEq => {
                        if !module.types.is_eq_comparable(lty) || dty != TypeTable::BOOL {
                            return Err(err(
                                DiagnosticCode::VS0403,
                                "equality op requires comparable type and Bool dst",
                            ));
                        }
                    }
                    BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                        if !module.types.is_orderable(lty) || dty != TypeTable::BOOL {
                            return Err(err(
                                DiagnosticCode::VS0403,
                                "ordering op requires orderable type and Bool dst",
                            ));
                        }
                    }
                    BinOp::Add => {
                        let valid = lty == TypeTable::INT
                            || lty == TypeTable::DECIMAL
                            || lty == TypeTable::TEXT;
                        if !valid || dty != lty {
                            return Err(err(DiagnosticCode::VS0403, "invalid Add operand type"));
                        }
                    }
                    BinOp::Sub | BinOp::Mul => {
                        let valid = lty == TypeTable::INT || lty == TypeTable::DECIMAL;
                        if !valid || dty != lty {
                            return Err(err(
                                DiagnosticCode::VS0403,
                                "invalid Sub/Mul operand type",
                            ));
                        }
                    }
                    BinOp::Div | BinOp::Mod => {
                        if lty != TypeTable::INT || dty != TypeTable::INT {
                            return Err(err(
                                DiagnosticCode::VS0403,
                                "Div/Mod requires Int (Decimal uses decimal.divide)",
                            ));
                        }
                    }
                }
            }
            PirOp::MakeList {
                dst,
                elem_ty,
                items,
            } => {
                let dty = slot_ty(r, *dst)?;
                match module.types.get(dty) {
                    Some(TypeKind::List(inner)) if inner == *elem_ty => {}
                    _ => return Err(err(DiagnosticCode::VS0403, "MakeList dst must be List[T]")),
                }
                for item in items {
                    if slot_ty(r, *item)? != *elem_ty {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "MakeList item slot type mismatch",
                        ));
                    }
                }
            }
            PirOp::ListLen { dst, list } => {
                if slot_ty(r, *dst)? != TypeTable::INT
                    || !matches!(
                        module.types.get(slot_ty(r, *list)?),
                        Some(TypeKind::List(_))
                    )
                {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "ListLen requires List[T] and Int dst",
                    ));
                }
            }
            PirOp::ListGet { dst, list, index } => {
                if slot_ty(r, *index)? != TypeTable::INT {
                    return Err(err(DiagnosticCode::VS0403, "ListGet index must be Int"));
                }
                match module.types.get(slot_ty(r, *list)?) {
                    Some(TypeKind::List(elem)) if elem == slot_ty(r, *dst)? => {}
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "ListGet list/dst type mismatch",
                        ))
                    }
                }
            }
            PirOp::TextLen { dst, text } => {
                if slot_ty(r, *dst)? != TypeTable::INT || slot_ty(r, *text)? != TypeTable::TEXT {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "TextLen requires Text and Int dst",
                    ));
                }
            }
            PirOp::Range { dst, start, stop } => {
                if slot_ty(r, *start)? != TypeTable::INT || slot_ty(r, *stop)? != TypeTable::INT {
                    return Err(err(DiagnosticCode::VS0403, "Range bounds must be Int"));
                }
                match module.types.get(slot_ty(r, *dst)?) {
                    Some(TypeKind::List(elem)) if elem == TypeTable::INT => {}
                    _ => return Err(err(DiagnosticCode::VS0403, "Range dst must be List[Int]")),
                }
            }
            PirOp::MakeRecord {
                dst,
                record_id,
                fields,
            } => {
                let rec = module
                    .types
                    .records
                    .get(record_id.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "RecordId out of bounds"))?;
                match module.types.get(slot_ty(r, *dst)?) {
                    Some(TypeKind::Record(rid)) if rid == *record_id => {}
                    _ => return Err(err(DiagnosticCode::VS0403, "MakeRecord dst type mismatch")),
                }
                if fields.len() != rec.fields.len() {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "MakeRecord field count mismatch",
                    ));
                }
                for (slot, (_, expected_ty)) in fields.iter().zip(rec.fields.iter()) {
                    if slot_ty(r, *slot)? != *expected_ty {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "MakeRecord field slot type mismatch",
                        ));
                    }
                }
            }
            PirOp::FieldGet {
                dst,
                record,
                field_idx,
            } => {
                let rec_id = match module.types.get(slot_ty(r, *record)?) {
                    Some(TypeKind::Record(id)) => id,
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "FieldGet base must be a Record",
                        ))
                    }
                };
                let rec = module
                    .types
                    .records
                    .get(rec_id.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "RecordId out of bounds"))?;
                let (_, fty) = rec.fields.get(*field_idx as usize).ok_or_else(|| {
                    err(DiagnosticCode::VS0402, "FieldGet field_idx out of bounds")
                })?;
                if slot_ty(r, *dst)? != *fty {
                    return Err(err(DiagnosticCode::VS0403, "FieldGet dst type mismatch"));
                }
            }
            PirOp::ErrorField {
                dst, err: err_s, ..
            } => {
                if slot_ty(r, *err_s)? != TypeTable::ERROR || slot_ty(r, *dst)? != TypeTable::TEXT {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "ErrorField requires Error and Text dst",
                    ));
                }
            }
            PirOp::OptionNone { dst, inner_ty } => {
                if module.types.get(*inner_ty).is_none() {
                    return Err(err(DiagnosticCode::VS0402, "OptionNone invalid inner_ty"));
                }
                match module.types.get(slot_ty(r, *dst)?) {
                    Some(TypeKind::Option(inner)) if inner == *inner_ty => {}
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "OptionNone dst must be Option[T]",
                        ))
                    }
                }
            }
            PirOp::OptionSome { dst, val } => {
                let vty = slot_ty(r, *val)?;
                match module.types.get(slot_ty(r, *dst)?) {
                    Some(TypeKind::Option(inner)) if inner == vty => {}
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "OptionSome dst must be Option[T]",
                        ))
                    }
                }
            }
            PirOp::OptionRequire { dst, opt, msg } => {
                if let Some(m) = msg {
                    if slot_ty(r, *m)? != TypeTable::TEXT {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "OptionRequire msg must be Text",
                        ));
                    }
                }
                match module.types.get(slot_ty(r, *opt)?) {
                    Some(TypeKind::Option(inner)) if inner == slot_ty(r, *dst)? => {}
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "OptionRequire opt/dst type mismatch",
                        ))
                    }
                }
            }
            PirOp::OptionOrElse { dst, opt, default } => {
                let dty = slot_ty(r, *dst)?;
                if slot_ty(r, *default)? != dty {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "OptionOrElse default/dst type mismatch",
                    ));
                }
                match module.types.get(slot_ty(r, *opt)?) {
                    Some(TypeKind::Option(inner)) if inner == dty => {}
                    _ => {
                        return Err(err(
                            DiagnosticCode::VS0403,
                            "OptionOrElse opt/dst type mismatch",
                        ))
                    }
                }
            }
            PirOp::DecimalFromInt { dst, val } => {
                if slot_ty(r, *dst)? != TypeTable::DECIMAL || slot_ty(r, *val)? != TypeTable::INT {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "DecimalFromInt requires Int -> Decimal",
                    ));
                }
            }
            PirOp::DecimalDivide {
                dst,
                lhs,
                rhs,
                scale,
                ..
            } => {
                if slot_ty(r, *dst)? != TypeTable::DECIMAL
                    || slot_ty(r, *lhs)? != TypeTable::DECIMAL
                    || slot_ty(r, *rhs)? != TypeTable::DECIMAL
                    || slot_ty(r, *scale)? != TypeTable::INT
                {
                    return Err(err(
                        DiagnosticCode::VS0403,
                        "DecimalDivide requires (Decimal, Decimal, Int) -> Decimal",
                    ));
                }
            }
            PirOp::Call { dst, routine, args } => {
                let callee = module
                    .routines
                    .get(routine.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "Call RoutineId out of bounds"))?;
                if effect_rank(callee.declared_effect) > effect_rank(r.declared_effect) {
                    return Err(err(
                        DiagnosticCode::VS0301,
                        format!(
                            "routine '{}' cannot call higher-effect routine '{}'",
                            r.name, callee.name
                        ),
                    ));
                }
                if args.len() != callee.param_count as usize {
                    return Err(err(DiagnosticCode::VS0403, "Call argument count mismatch"));
                }
                for (idx, arg_slot) in args.iter().enumerate() {
                    if slot_ty(r, *arg_slot)? != callee.slots[idx] {
                        return Err(err(DiagnosticCode::VS0403, "Call argument type mismatch"));
                    }
                }
                match dst {
                    Some(d) if slot_ty(r, *d)? != callee.return_type => {
                        return Err(err(DiagnosticCode::VS0403, "Call return type mismatch"));
                    }
                    Some(_) | None => {
                        // Valid return slot or standalone call discarding result
                    }
                }
            }
            PirOp::FuelCheck | PirOp::LoopReset { .. } | PirOp::LoopTick { .. } => {}
            PirOp::Query { dst, bindings, .. } => {
                if pure_only {
                    return Err(err(
                        DiagnosticCode::VS0407,
                        "database Query op is disallowed in EP03-B pure PIR",
                    ));
                }
                let _ = slot_ty(r, *dst)?;
                for b in bindings {
                    let _ = slot_ty(r, *b)?;
                }
            }
        }
    }

    match &block.term {
        PirTerm::Jump(target) => check_block_id(r, *target)?,
        PirTerm::Branch { cond, yes, no } => {
            if slot_ty(r, *cond)? != TypeTable::BOOL {
                return Err(err(DiagnosticCode::VS0403, "Branch condition must be Bool"));
            }
            check_block_id(r, *yes)?;
            check_block_id(r, *no)?;
        }
        PirTerm::Return(slot) => match slot {
            Some(s) => {
                if r.return_type == TypeTable::UNIT {
                    return Err(err(
                        DiagnosticCode::VS0305,
                        "Unit routine cannot return a value",
                    ));
                }
                if slot_ty(r, *s)? != r.return_type {
                    return Err(err(DiagnosticCode::VS0403, "Return slot type mismatch"));
                }
            }
            None => {
                if r.return_type != TypeTable::UNIT {
                    return Err(err(
                        DiagnosticCode::VS0305,
                        "non-Unit routine must return a value",
                    ));
                }
            }
        },
        PirTerm::Raise(ue) => {
            if r.declared_effect != EffectKind::Pure {
                return Err(err(
                    DiagnosticCode::VS0405,
                    "Raise terminator permitted only in PURE routines in PIR",
                ));
            }
            if (ue.0 as usize) >= module.user_errors.len() {
                return Err(err(DiagnosticCode::VS0402, "UserErrorId out of bounds"));
            }
        }
    }

    Ok(())
}

fn op_reads(op: &PirOp, out: &mut Vec<SlotId>) {
    out.clear();
    match op {
        PirOp::Const { .. }
        | PirOp::OptionNone { .. }
        | PirOp::FuelCheck
        | PirOp::LoopReset { .. }
        | PirOp::LoopTick { .. } => {}
        PirOp::Copy { src, .. } => out.push(*src),
        PirOp::Unary { operand, .. } => out.push(*operand),
        PirOp::CheckedBin { lhs, rhs, .. } => {
            out.push(*lhs);
            out.push(*rhs);
        }
        PirOp::MakeList { items, .. } => out.extend_from_slice(items),
        PirOp::ListLen { list, .. } => out.push(*list),
        PirOp::ListGet { list, index, .. } => {
            out.push(*list);
            out.push(*index);
        }
        PirOp::TextLen { text, .. } => out.push(*text),
        PirOp::Range { start, stop, .. } => {
            out.push(*start);
            out.push(*stop);
        }
        PirOp::MakeRecord { fields, .. } => out.extend_from_slice(fields),
        PirOp::FieldGet { record, .. } => out.push(*record),
        PirOp::ErrorField { err, .. } => out.push(*err),
        PirOp::OptionSome { val, .. } => out.push(*val),
        PirOp::OptionRequire { opt, msg, .. } => {
            out.push(*opt);
            if let Some(m) = msg {
                out.push(*m);
            }
        }
        PirOp::OptionOrElse { opt, default, .. } => {
            out.push(*opt);
            out.push(*default);
        }
        PirOp::DecimalFromInt { val, .. } => out.push(*val),
        PirOp::DecimalDivide {
            lhs, rhs, scale, ..
        } => {
            out.push(*lhs);
            out.push(*rhs);
            out.push(*scale);
        }
        PirOp::Call { args, .. } => out.extend_from_slice(args),
        PirOp::Query { bindings, .. } => out.extend_from_slice(bindings),
    }
}

fn op_write(op: &PirOp) -> Option<SlotId> {
    match op {
        PirOp::Const { dst, .. }
        | PirOp::Copy { dst, .. }
        | PirOp::Unary { dst, .. }
        | PirOp::CheckedBin { dst, .. }
        | PirOp::MakeList { dst, .. }
        | PirOp::ListLen { dst, .. }
        | PirOp::ListGet { dst, .. }
        | PirOp::TextLen { dst, .. }
        | PirOp::Range { dst, .. }
        | PirOp::MakeRecord { dst, .. }
        | PirOp::FieldGet { dst, .. }
        | PirOp::ErrorField { dst, .. }
        | PirOp::OptionNone { dst, .. }
        | PirOp::OptionSome { dst, .. }
        | PirOp::OptionRequire { dst, .. }
        | PirOp::OptionOrElse { dst, .. }
        | PirOp::DecimalFromInt { dst, .. }
        | PirOp::DecimalDivide { dst, .. }
        | PirOp::Query { dst, .. } => Some(*dst),
        PirOp::Call { dst, .. } => *dst,
        PirOp::FuelCheck | PirOp::LoopReset { .. } | PirOp::LoopTick { .. } => None,
    }
}

fn compute_reachable_blocks(r: &PirRoutine) -> Vec<bool> {
    let n_blocks = r.blocks.len();
    let mut reachable = vec![false; n_blocks];
    let mut queue = VecDeque::new();
    reachable[0] = true;
    queue.push_back(0usize);
    while let Some(b) = queue.pop_front() {
        let succs = match &r.blocks[b].term {
            PirTerm::Jump(t) if (t.0 as usize) < n_blocks => vec![t.0 as usize],
            PirTerm::Branch { yes, no, .. } => {
                let mut v = Vec::new();
                if (yes.0 as usize) < n_blocks {
                    v.push(yes.0 as usize);
                }
                if (no.0 as usize) < n_blocks {
                    v.push(no.0 as usize);
                }
                v
            }
            _ => vec![],
        };
        for s in succs {
            if !reachable[s] {
                reachable[s] = true;
                queue.push_back(s);
            }
        }
        for er in &r.exception_regions {
            if er.try_blocks.iter().any(|tb| tb.0 as usize == b) {
                let h = er.handler_block.0 as usize;
                if h < n_blocks && !reachable[h] {
                    reachable[h] = true;
                    queue.push_back(h);
                }
            }
        }
    }
    reachable
}

fn verify_definite_init(r: &PirRoutine, reachable: &[bool]) -> Result<(), Diagnostic> {
    let n_blocks = r.blocks.len();
    let n_slots = r.slots.len();
    if n_blocks == 0 {
        return Err(err(
            DiagnosticCode::VS0402,
            "routine must have at least one basic block",
        ));
    }

    // Forward must-init dataflow: None = unvisited, Some(Vec<bool>) = definitely initialized slots
    let mut in_state: Vec<Option<Vec<bool>>> = vec![None; n_blocks];
    let mut entry_init = vec![false; n_slots];
    for slot in entry_init.iter_mut().take(r.param_count as usize) {
        *slot = true;
    }
    in_state[0] = Some(entry_init);

    let mut worklist = VecDeque::new();
    worklist.push_back(0usize);
    let mut reads_buf = Vec::new();

    while let Some(b) = worklist.pop_front() {
        let Some(mut cur) = in_state.get(b).and_then(|s| s.clone()) else {
            continue;
        };
        let Some(block) = r.blocks.get(b) else {
            return Err(err(DiagnosticCode::VS0402, "block index out of bounds"));
        };
        for op in &block.ops {
            op_reads(op, &mut reads_buf);
            if let Some(w) = op_write(op) {
                let slot = cur
                    .get_mut(w.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "write slot index out of bounds"))?;
                *slot = true;
            }
        }
        let succs = match &block.term {
            PirTerm::Jump(t) => vec![t.0 as usize],
            PirTerm::Branch { yes, no, .. } => vec![yes.0 as usize, no.0 as usize],
            PirTerm::Return(_) | PirTerm::Raise(_) => vec![],
        };
        for s in succs {
            let slot_state = in_state
                .get_mut(s)
                .ok_or_else(|| err(DiagnosticCode::VS0402, "successor block out of bounds"))?;
            let changed = match slot_state {
                None => {
                    *slot_state = Some(cur.clone());
                    true
                }
                Some(existing) => {
                    let mut c = false;
                    for (e, &v) in existing.iter_mut().zip(cur.iter()) {
                        if *e && !v {
                            *e = false;
                            c = true;
                        }
                    }
                    c
                }
            };
            if changed {
                worklist.push_back(s);
            }
        }

        // Propagate try-block entry state + err_slot to exception handler
        if let Some(entry_s) = in_state.get(b).and_then(|s| s.clone()) {
            for er in &r.exception_regions {
                if er.try_blocks.iter().any(|tb| tb.0 as usize == b) {
                    let h = er.handler_block.0 as usize;
                    let mut propagated = entry_s.clone();
                    let err_slot = propagated.get_mut(er.err_slot.0 as usize).ok_or_else(|| {
                        err(DiagnosticCode::VS0402, "exception err_slot out of bounds")
                    })?;
                    *err_slot = true;
                    let h_state = in_state.get_mut(h).ok_or_else(|| {
                        err(DiagnosticCode::VS0402, "handler block out of bounds")
                    })?;
                    let changed = match h_state {
                        None => {
                            *h_state = Some(propagated);
                            true
                        }
                        Some(existing) => {
                            let mut c = false;
                            for (e, &v) in existing.iter_mut().zip(propagated.iter()) {
                                if *e && !v {
                                    *e = false;
                                    c = true;
                                }
                            }
                            c
                        }
                    };
                    if changed {
                        worklist.push_back(h);
                    }
                }
            }
        }
    }

    // Final check: verify every read in every reachable block is definitely initialized
    for (b, block) in r.blocks.iter().enumerate() {
        if !reachable.get(b).copied().unwrap_or(false) {
            continue;
        }
        let Some(mut cur) = in_state.get(b).and_then(|s| s.clone()) else {
            continue;
        };
        for op in &block.ops {
            op_reads(op, &mut reads_buf);
            for rs in &reads_buf {
                let is_init = cur
                    .get(rs.0 as usize)
                    .copied()
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "read slot index out of bounds"))?;
                if !is_init {
                    return Err(err(
                        DiagnosticCode::VS0404,
                        format!("use of uninitialized slot {} in block {}", rs.0, b),
                    ));
                }
            }
            if let Some(w) = op_write(op) {
                let slot = cur
                    .get_mut(w.0 as usize)
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "write slot index out of bounds"))?;
                *slot = true;
            }
        }
        match &block.term {
            PirTerm::Branch { cond, .. } => {
                let is_init = cur
                    .get(cond.0 as usize)
                    .copied()
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "branch cond slot out of bounds"))?;
                if !is_init {
                    return Err(err(
                        DiagnosticCode::VS0404,
                        format!("branch on uninitialized slot {} in block {}", cond.0, b),
                    ));
                }
            }
            PirTerm::Return(Some(s)) => {
                let is_init = cur
                    .get(s.0 as usize)
                    .copied()
                    .ok_or_else(|| err(DiagnosticCode::VS0402, "return slot out of bounds"))?;
                if !is_init {
                    return Err(err(
                        DiagnosticCode::VS0404,
                        format!("return of uninitialized slot {} in block {}", s.0, b),
                    ));
                }
            }
            _ => {}
        }
    }

    Ok(())
}

/// Verifies every reachable cycle (SCC with >1 node or self-loop) in the CFG contains
/// both a `LoopTick` and a `FuelCheck`.
fn verify_loop_fuel_cycles(blocks: &[PirBlock], reachable: &[bool]) -> Result<(), Diagnostic> {
    let n = blocks.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, b) in blocks.iter().enumerate() {
        if !reachable[i] {
            continue;
        }
        match &b.term {
            PirTerm::Jump(t) => adj[i].push(t.0 as usize),
            PirTerm::Branch { yes, no, .. } => {
                adj[i].push(yes.0 as usize);
                adj[i].push(no.0 as usize);
            }
            PirTerm::Return(_) | PirTerm::Raise(_) => {}
        }
    }

    // Iterative Tarjan SCC
    let mut index = 0usize;
    let mut indices = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack = Vec::new();
    let mut sccs: Vec<Vec<usize>> = Vec::new();

    for start in 0..n {
        if !reachable[start] || indices[start] != usize::MAX {
            continue;
        }
        let mut dfs_stack: Vec<(usize, usize)> = vec![(start, 0)];
        indices[start] = index;
        lowlink[start] = index;
        index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;

        while let Some((v, cursor)) = dfs_stack.pop() {
            if cursor < adj[v].len() {
                let w = adj[v][cursor];
                dfs_stack.push((v, cursor + 1));
                if indices[w] == usize::MAX {
                    indices[w] = index;
                    lowlink[w] = index;
                    index += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    dfs_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                if let Some(&(parent, _)) = dfs_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
                if lowlink[v] == indices[v] {
                    let mut scc = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(scc);
                }
            }
        }
    }

    for scc in sccs {
        let is_cycle = if scc.len() > 1 {
            true
        } else {
            let b = scc[0];
            adj[b].contains(&b)
        };
        if !is_cycle {
            continue;
        }
        let mut has_tick = false;
        let mut has_fuel = false;
        for &b in &scc {
            for op in &blocks[b].ops {
                match op {
                    PirOp::LoopTick { .. } => has_tick = true,
                    PirOp::FuelCheck => has_fuel = true,
                    _ => {}
                }
            }
        }
        if !has_tick || !has_fuel {
            return Err(err(
                DiagnosticCode::VS0406,
                "PIR loop cycle missing mandatory LoopTick or FuelCheck",
            ));
        }
    }

    Ok(())
}
