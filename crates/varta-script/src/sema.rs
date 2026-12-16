use std::collections::{HashMap, HashSet};

use varta_types::{Decimal, RoundingMode};

use crate::ast::{
    AstArena, AstModule, BinOp, Decl, EffectKind, Expr, ExprId, Literal, Stmt, StmtId, TypeExpr,
    TypeId, UnaryOp,
};
use crate::diag::{Diagnostic, DiagnosticBag, DiagnosticCode, Span};
use crate::limits::CompilerLimits;
use crate::parser::parse_bytes;
use crate::pir::{
    BlockId, ConstId, ExceptionRegion, LoopId, PirBlock, PirConst, PirModule, PirOp, PirRoutine,
    PirTerm, PirUserError, RoutineId, RuntimeLimits, SlotId, UserErrorId, PIR_FORMAT_VERSION,
};
use crate::types::{RecordDef, RecordId, TyId, TypeKind, TypeTable};
use crate::verifier::verify_pir_pure;

/// Compilation options for `EP03-B`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompileOptions {
    pub limits: CompilerLimits,
    pub runtime_limits: RuntimeLimits,
    /// Enable conservative constant folding on verified PIR.
    pub optimize: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            limits: CompilerLimits::default(),
            runtime_limits: RuntimeLimits::default(),
            optimize: true,
        }
    }
}

/// Output of compiling a VartaScript module (`EP03-B`).
#[derive(Debug, Clone)]
pub struct CompileOutput {
    pub pir: Option<PirModule>,
    pub diagnostics: Vec<Diagnostic>,
}

impl CompileOutput {
    /// Returns `true` if compilation and PIR verification succeeded with zero errors.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.pir.is_some() && self.diagnostics.is_empty()
    }
}

/// Compiles VartaScript source `&str` into a verified [`PirModule`].
#[must_use]
pub fn compile_str(src: &str, opts: &CompileOptions) -> CompileOutput {
    compile_bytes(src.as_bytes(), opts)
}

/// Compiles raw VartaScript source bytes into a verified [`PirModule`].
#[must_use]
pub fn compile_bytes(bytes: &[u8], opts: &CompileOptions) -> CompileOutput {
    let parsed = parse_bytes(bytes, &opts.limits);
    if !parsed.is_ok() {
        return CompileOutput {
            pir: None,
            diagnostics: parsed.diagnostics,
        };
    }
    let Some(module) = parsed.module else {
        return CompileOutput {
            pir: None,
            diagnostics: parsed.diagnostics,
        };
    };
    compile_ast(&module, &parsed.arena, opts)
}

#[derive(Debug, Clone)]
struct RoutineSig {
    id: RoutineId,
    name: String,
    params: Vec<(String, TyId)>,
    return_type: TyId,
    declared_effect: EffectKind,
    span: Span,
}

#[derive(Debug, Clone, Copy)]
struct LocalBinding {
    slot: SlotId,
    ty: TyId,
    mutable: bool,
}

/// Compiles a parsed [`AstModule`] + [`AstArena`] into a verified [`PirModule`].
#[must_use]
pub fn compile_ast(ast: &AstModule, arena: &AstArena, opts: &CompileOptions) -> CompileOutput {
    let mut diags = DiagnosticBag::new(opts.limits.max_errors);
    let mut types = TypeTable::new();
    let mut record_map: HashMap<String, RecordId> = HashMap::new();
    let mut routine_map: HashMap<String, RoutineSig> = HashMap::new();

    let module_name = ast
        .name
        .segments
        .as_range()
        .map(|i| arena.idents[i].name.as_str())
        .collect::<Vec<_>>()
        .join(".");

    let decl_ids = &arena.decl_lists[ast.name_decls_range(ast)];

    // Pass 1a: collect record names
    let mut record_decls = Vec::new();
    for &did in decl_ids {
        if let Decl::Record { name, fields, span } = &arena.decls[did.0 as usize] {
            if record_map.contains_key(&name.name) {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0201,
                    name.span,
                    format!("duplicate record declaration '{}'", name.name),
                ));
                continue;
            }
            let rid = RecordId(u32::try_from(types.records.len()).unwrap_or(u32::MAX));
            record_map.insert(name.name.clone(), rid);
            types.records.push(RecordDef {
                name: name.name.clone(),
                fields: Vec::new(),
            });
            types.intern_record(rid);
            record_decls.push((rid, *fields, *span));
        }
    }

    // Pass 1b: resolve record fields and check cycles
    for (rid, fields_range, _) in record_decls {
        let mut resolved_fields = Vec::new();
        let mut seen_fields = HashSet::new();
        for f in &arena.fields[fields_range.as_range()] {
            if !seen_fields.insert(f.name.name.as_str()) {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0201,
                    f.name.span,
                    format!("duplicate field '{}' in record", f.name.name),
                ));
                continue;
            }
            if let Some(fty) = resolve_type(f.ty, arena, &mut types, &record_map, &mut diags) {
                resolved_fields.push((f.name.name.clone(), fty));
            }
        }
        types.records[rid.0 as usize].fields = resolved_fields;
    }
    check_ast_record_cycles(&types, ast.span, &mut diags);

    // Pass 1c: collect routine signatures
    let mut routine_bodies = Vec::new();
    for &did in decl_ids {
        match &arena.decls[did.0 as usize] {
            Decl::Record { .. } => {}
            Decl::Function {
                name,
                params,
                return_type,
                effect,
                body,
                span,
            }
            | Decl::Procedure {
                name,
                params,
                return_type,
                effect,
                body,
                span,
            } => {
                if record_map.contains_key(&name.name) || routine_map.contains_key(&name.name) {
                    diags.push(Diagnostic::error(
                        DiagnosticCode::VS0201,
                        name.span,
                        format!("duplicate top-level declaration '{}'", name.name),
                    ));
                    continue;
                }
                let mut resolved_params = Vec::new();
                let mut seen_params = HashSet::new();
                for p in &arena.params[params.as_range()] {
                    if !seen_params.insert(p.name.name.as_str()) {
                        diags.push(Diagnostic::error(
                            DiagnosticCode::VS0201,
                            p.name.span,
                            format!("duplicate parameter '{}'", p.name.name),
                        ));
                        continue;
                    }
                    if let Some(pty) =
                        resolve_type(p.ty, arena, &mut types, &record_map, &mut diags)
                    {
                        resolved_params.push((p.name.name.clone(), pty));
                    }
                }
                let ret_ty = resolve_type(*return_type, arena, &mut types, &record_map, &mut diags)
                    .unwrap_or(TypeTable::UNIT);
                let rid = RoutineId(u32::try_from(routine_bodies.len()).unwrap_or(u32::MAX));
                let sig = RoutineSig {
                    id: rid,
                    name: name.name.clone(),
                    params: resolved_params,
                    return_type: ret_ty,
                    declared_effect: *effect,
                    span: *span,
                };
                routine_map.insert(name.name.clone(), sig.clone());
                routine_bodies.push((sig, *body));
            }
        }
    }

    if diags.has_errors() {
        return CompileOutput {
            pir: None,
            diagnostics: diags.into_vec(),
        };
    }

    // Pass 2: check & lower each routine body
    let mut consts = Vec::new();
    let mut user_errors = Vec::new();
    let mut pir_routines = Vec::with_capacity(routine_bodies.len());
    let mut call_edges: Vec<Vec<(RoutineId, Span)>> = vec![Vec::new(); routine_bodies.len()];
    let mut direct_effects: Vec<EffectKind> = Vec::with_capacity(routine_bodies.len());

    for (idx, (sig, body_range)) in routine_bodies.iter().enumerate() {
        let mut ctx = RoutineBuilder {
            arena,
            types: &mut types,
            record_map: &record_map,
            routine_map: &routine_map,
            consts: &mut consts,
            user_errors: &mut user_errors,
            diags: &mut diags,
            opts,
            sig,
            slots: Vec::new(),
            blocks: vec![PirBlock {
                ops: Vec::new(),
                term: PirTerm::Jump(BlockId(0)),
            }],
            cur_block: BlockId(0),
            terminated: false,
            scopes: vec![HashMap::new()],
            routine_used_names: HashSet::new(),
            loop_stack: Vec::new(),
            next_loop_id: 0,
            exception_regions: Vec::new(),
            callees: Vec::new(),
            direct_effect: EffectKind::Pure,
        };
        for (pname, pty) in &sig.params {
            let slot = ctx.alloc_slot(*pty);
            ctx.scopes[0].insert(
                pname.clone(),
                LocalBinding {
                    slot,
                    ty: *pty,
                    mutable: false,
                },
            );
            ctx.routine_used_names.insert(pname.clone());
        }

        let stmts = &arena.stmt_lists[body_range.as_range()];
        ctx.lower_stmt_list(stmts);

        if !ctx.terminated {
            if sig.return_type == TypeTable::UNIT {
                ctx.set_term(PirTerm::Return(None));
            } else {
                ctx.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0305,
                    sig.span,
                    format!(
                        "routine '{}' must return a value on all reachable paths",
                        sig.name
                    ),
                ));
            }
        }

        call_edges[idx] = ctx.callees;
        direct_effects.push(ctx.direct_effect);
        pir_routines.push(PirRoutine {
            name: sig.name.clone(),
            param_count: u32::try_from(sig.params.len()).unwrap_or(u32::MAX),
            return_type: sig.return_type,
            declared_effect: sig.declared_effect,
            inferred_effect: EffectKind::Pure, // filled in Pass 3
            slots: ctx.slots,
            blocks: ctx.blocks,
            exception_regions: ctx.exception_regions,
        });
    }

    // Pass 3: call DAG cycle check + transitive effect inference
    let n_routines = pir_routines.len();
    let mut state = vec![0u8; n_routines];
    for start in 0..n_routines {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((u, cursor)) = stack.pop() {
            if cursor < call_edges[u].len() {
                let (callee_id, call_span) = call_edges[u][cursor];
                let v = callee_id.0 as usize;
                stack.push((u, cursor + 1));
                if state[v] == 1 {
                    diags.push(Diagnostic::error(
                        DiagnosticCode::VS0302,
                        call_span,
                        format!(
                            "recursive call from '{}' to '{}' is disallowed",
                            pir_routines[u].name, pir_routines[v].name
                        ),
                    ));
                } else if state[v] == 0 {
                    state[v] = 1;
                    stack.push((v, 0));
                }
            } else {
                state[u] = 2;
            }
        }
    }

    if !diags.has_errors() {
        // Compute transitive effect bottom-up (safe since DAG)
        let mut memo: Vec<Option<EffectKind>> = vec![None; n_routines];
        for i in 0..n_routines {
            let eff = compute_transitive_effect(i, &call_edges, &direct_effects, &mut memo);
            pir_routines[i].inferred_effect = eff;
            if effect_rank(eff) > effect_rank(pir_routines[i].declared_effect) {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0301,
                    routine_bodies[i].0.span,
                    format!(
                        "routine '{}' declared as {:?} but requires {:?} effect",
                        pir_routines[i].name, pir_routines[i].declared_effect, eff
                    ),
                ));
            }
        }
    }

    if diags.has_errors() {
        return CompileOutput {
            pir: None,
            diagnostics: diags.into_vec(),
        };
    }

    let mut pir = PirModule {
        version: PIR_FORMAT_VERSION,
        module_name,
        types,
        consts,
        user_errors,
        routines: pir_routines,
    };

    if opts.optimize {
        optimize_pir(&mut pir);
    }

    // Mandatory PIR verification (including EP03-B pure-only boundary)
    if let Err(d) = verify_pir_pure(&pir, &opts.limits) {
        diags.push(d);
        return CompileOutput {
            pir: None,
            diagnostics: diags.into_vec(),
        };
    }

    CompileOutput {
        pir: Some(pir),
        diagnostics: diags.into_vec(),
    }
}

trait AstModuleExt {
    fn name_decls_range(&self, ast: &AstModule) -> std::ops::Range<usize>;
}

impl AstModuleExt for AstModule {
    fn name_decls_range(&self, ast: &AstModule) -> std::ops::Range<usize> {
        ast.decls.as_range()
    }
}

fn effect_rank(e: EffectKind) -> u8 {
    match e {
        EffectKind::Pure => 0,
        EffectKind::Read => 1,
        EffectKind::Write => 2,
    }
}

fn max_effect(a: EffectKind, b: EffectKind) -> EffectKind {
    if effect_rank(a) >= effect_rank(b) {
        a
    } else {
        b
    }
}

fn compute_transitive_effect(
    idx: usize,
    call_edges: &[Vec<(RoutineId, Span)>],
    direct_effects: &[EffectKind],
    memo: &mut [Option<EffectKind>],
) -> EffectKind {
    if let Some(e) = memo[idx] {
        return e;
    }
    let mut eff = direct_effects[idx];
    for (callee, _) in &call_edges[idx] {
        let ce = compute_transitive_effect(callee.0 as usize, call_edges, direct_effects, memo);
        eff = max_effect(eff, ce);
    }
    memo[idx] = Some(eff);
    eff
}

fn resolve_type(
    ty_id: TypeId,
    arena: &AstArena,
    types: &mut TypeTable,
    record_map: &HashMap<String, RecordId>,
    diags: &mut DiagnosticBag,
) -> Option<TyId> {
    let te: &TypeExpr = &arena.types[ty_id.0 as usize];
    let args = &arena.type_lists[te.args.as_range()];
    match te.name.name.as_str() {
        "Bool" => expect_no_type_args(te.name.span, args, TypeTable::BOOL, diags),
        "Int" => expect_no_type_args(te.name.span, args, TypeTable::INT, diags),
        "Decimal" => expect_no_type_args(te.name.span, args, TypeTable::DECIMAL, diags),
        "Text" => expect_no_type_args(te.name.span, args, TypeTable::TEXT, diags),
        "Bytes" => expect_no_type_args(te.name.span, args, TypeTable::BYTES, diags),
        "Date" => expect_no_type_args(te.name.span, args, TypeTable::DATE, diags),
        "Timestamp" => expect_no_type_args(te.name.span, args, TypeTable::TIMESTAMP, diags),
        "Unit" => expect_no_type_args(te.name.span, args, TypeTable::UNIT, diags),
        "Error" => expect_no_type_args(te.name.span, args, TypeTable::ERROR, diags),
        "List" => {
            if args.len() != 1 {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0204,
                    te.span,
                    "List[T] requires exactly 1 type argument",
                ));
                return None;
            }
            let inner = resolve_type(args[0], arena, types, record_map, diags)?;
            Some(types.intern_list(inner))
        }
        "Option" => {
            if args.len() != 1 {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0204,
                    te.span,
                    "Option[T] requires exactly 1 type argument",
                ));
                return None;
            }
            let inner = resolve_type(args[0], arena, types, record_map, diags)?;
            Some(types.intern_option(inner))
        }
        other => {
            if !args.is_empty() {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0204,
                    te.span,
                    format!("nominal record '{}' does not accept type arguments", other),
                ));
                return None;
            }
            if let Some(&rid) = record_map.get(other) {
                Some(types.intern_record(rid))
            } else {
                diags.push(Diagnostic::error(
                    DiagnosticCode::VS0202,
                    te.name.span,
                    format!("undeclared type '{}'", other),
                ));
                None
            }
        }
    }
}

fn expect_no_type_args(
    span: Span,
    args: &[TypeId],
    ty: TyId,
    diags: &mut DiagnosticBag,
) -> Option<TyId> {
    if !args.is_empty() {
        diags.push(Diagnostic::error(
            DiagnosticCode::VS0204,
            span,
            "primitive type does not accept type arguments",
        ));
        return None;
    }
    Some(ty)
}

fn check_ast_record_cycles(types: &TypeTable, span: Span, diags: &mut DiagnosticBag) {
    let n = types.records.len();
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some((rec_idx, cursor)) = stack.pop() {
            let fields = &types.records[rec_idx].fields;
            if cursor < fields.len() {
                stack.push((rec_idx, cursor + 1));
                let mut ty = fields[cursor].1;
                loop {
                    match types.get(ty) {
                        Some(TypeKind::List(inner) | TypeKind::Option(inner)) => ty = inner,
                        Some(TypeKind::Record(dep_id)) => {
                            let dep = dep_id.0 as usize;
                            if state[dep] == 1 {
                                diags.push(Diagnostic::error(
                                    DiagnosticCode::VS0203,
                                    span,
                                    format!(
                                        "recursive record type cycle involving '{}'",
                                        types.records[dep].name
                                    ),
                                ));
                                return;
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
}

struct LoopTargets {
    break_block: BlockId,
    continue_block: BlockId,
}

struct RoutineBuilder<'a> {
    arena: &'a AstArena,
    types: &'a mut TypeTable,
    record_map: &'a HashMap<String, RecordId>,
    routine_map: &'a HashMap<String, RoutineSig>,
    consts: &'a mut Vec<PirConst>,
    user_errors: &'a mut Vec<PirUserError>,
    diags: &'a mut DiagnosticBag,
    opts: &'a CompileOptions,
    sig: &'a RoutineSig,
    slots: Vec<TyId>,
    blocks: Vec<PirBlock>,
    cur_block: BlockId,
    terminated: bool,
    scopes: Vec<HashMap<String, LocalBinding>>,
    routine_used_names: HashSet<String>,
    loop_stack: Vec<LoopTargets>,
    next_loop_id: u32,
    exception_regions: Vec<ExceptionRegion>,
    callees: Vec<(RoutineId, Span)>,
    direct_effect: EffectKind,
}

impl<'a> RoutineBuilder<'a> {
    fn alloc_slot(&mut self, ty: TyId) -> SlotId {
        let id = SlotId(u32::try_from(self.slots.len()).unwrap_or(u32::MAX));
        self.slots.push(ty);
        id
    }

    fn new_block(&mut self) -> BlockId {
        let id = BlockId(u32::try_from(self.blocks.len()).unwrap_or(u32::MAX));
        self.blocks.push(PirBlock {
            ops: Vec::new(),
            term: PirTerm::Return(None),
        });
        id
    }

    fn switch_to(&mut self, block: BlockId) {
        self.cur_block = block;
        self.terminated = false;
    }

    fn emit(&mut self, op: PirOp) {
        if !self.terminated {
            self.blocks[self.cur_block.0 as usize].ops.push(op);
        }
    }

    fn set_term(&mut self, term: PirTerm) {
        if !self.terminated {
            self.blocks[self.cur_block.0 as usize].term = term;
            self.terminated = true;
        }
    }

    fn add_const(&mut self, c: PirConst) -> ConstId {
        if let Some(pos) = self.consts.iter().position(|existing| *existing == c) {
            return ConstId(u32::try_from(pos).unwrap_or(u32::MAX));
        }
        let id = ConstId(u32::try_from(self.consts.len()).unwrap_or(u32::MAX));
        self.consts.push(c);
        id
    }

    fn lookup_var(&self, name: &str) -> Option<LocalBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(*b);
            }
        }
        None
    }

    fn declare_local(&mut self, name: &str, span: Span, ty: TyId, mutable: bool) -> Option<SlotId> {
        if self.routine_used_names.contains(name)
            || self.record_map.contains_key(name)
            || self.routine_map.contains_key(name)
        {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0201,
                span,
                format!("cannot redeclare or shadow symbol '{}'", name),
            ));
            return None;
        }
        let slot = self.alloc_slot(ty);
        self.routine_used_names.insert(name.to_string());
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name.to_string(), LocalBinding { slot, ty, mutable });
        }
        Some(slot)
    }

    fn lower_stmt_list(&mut self, stmts: &[StmtId]) {
        for &sid in stmts {
            if self.terminated {
                break;
            }
            self.lower_stmt(sid);
        }
    }

    fn lower_stmt(&mut self, sid: StmtId) {
        let stmt = self.arena.stmts[sid.0 as usize].clone();
        match stmt {
            Stmt::Pass { .. } => {}
            Stmt::Local {
                mutable,
                name,
                ty,
                init,
                ..
            } => {
                let expected = ty.and_then(|tid| {
                    resolve_type(tid, self.arena, self.types, self.record_map, self.diags)
                });
                let Some((val_slot, val_ty)) = self.lower_expr(init, expected) else {
                    return;
                };
                if let Some(exp) = expected {
                    if val_ty != exp {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            name.span,
                            format!(
                                "type mismatch in '{}' initialization: expected {}, found {}",
                                name.name,
                                self.types.display_name(exp),
                                self.types.display_name(val_ty)
                            ),
                        ));
                        return;
                    }
                }
                if val_ty == TypeTable::UNIT {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        name.span,
                        "cannot bind Unit value to a variable",
                    ));
                    return;
                }
                if let Some(dst) = self.declare_local(&name.name, name.span, val_ty, mutable) {
                    self.emit(PirOp::Copy { dst, src: val_slot });
                }
            }
            Stmt::Assign { target, value, .. } => {
                let Some(binding) = self.lookup_var(&target.name) else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0202,
                        target.span,
                        format!("undeclared variable '{}'", target.name),
                    ));
                    return;
                };
                if !binding.mutable {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0205,
                        target.span,
                        format!("cannot assign to immutable binding '{}'", target.name),
                    ));
                    return;
                }
                let Some((val_slot, val_ty)) = self.lower_expr(value, Some(binding.ty)) else {
                    return;
                };
                if val_ty != binding.ty {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        target.span,
                        format!(
                            "assignment type mismatch: expected {}, found {}",
                            self.types.display_name(binding.ty),
                            self.types.display_name(val_ty)
                        ),
                    ));
                    return;
                }
                self.emit(PirOp::Copy {
                    dst: binding.slot,
                    src: val_slot,
                });
            }
            Stmt::Return { value, span } => match value {
                Some(expr_id) => {
                    if self.sig.return_type == TypeTable::UNIT {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0305,
                            span,
                            "Unit routine cannot return a value",
                        ));
                        return;
                    }
                    let Some((val_slot, val_ty)) =
                        self.lower_expr(expr_id, Some(self.sig.return_type))
                    else {
                        return;
                    };
                    if val_ty != self.sig.return_type {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            span,
                            format!(
                                "return type mismatch: expected {}, found {}",
                                self.types.display_name(self.sig.return_type),
                                self.types.display_name(val_ty)
                            ),
                        ));
                        return;
                    }
                    self.set_term(PirTerm::Return(Some(val_slot)));
                }
                None => {
                    if self.sig.return_type != TypeTable::UNIT {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0305,
                            span,
                            "non-Unit routine must return a value",
                        ));
                        return;
                    }
                    self.set_term(PirTerm::Return(None));
                }
            },
            Stmt::RaiseError {
                code,
                code_span,
                message,
                message_span,
                ..
            } => {
                if code.is_empty()
                    || code.len() > 64
                    || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0210,
                        code_span,
                        "error code must be 1..=64 ASCII alphanumeric/underscore characters",
                    ));
                    return;
                }
                if message.len() > 256 || message.bytes().any(|b| b == 0) {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0210,
                        message_span,
                        "error message must be <= 256 UTF-8 bytes without NUL",
                    ));
                    return;
                }
                let ue_id = UserErrorId(u32::try_from(self.user_errors.len()).unwrap_or(u32::MAX));
                self.user_errors.push(PirUserError { code, message });
                self.set_term(PirTerm::Raise(ue_id));
            }
            Stmt::Break { span } => {
                let Some(top) = self.loop_stack.last() else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0306,
                        span,
                        "'break' outside of loop",
                    ));
                    return;
                };
                self.set_term(PirTerm::Jump(top.break_block));
            }
            Stmt::Continue { span } => {
                let Some(top) = self.loop_stack.last() else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0306,
                        span,
                        "'continue' outside of loop",
                    ));
                    return;
                };
                self.set_term(PirTerm::Jump(top.continue_block));
            }
            Stmt::CallStmt { expr, .. } => {
                let _ = self.lower_expr(expr, None);
            }
            Stmt::If {
                cond,
                then_body,
                elifs,
                else_body,
                span,
            } => {
                self.lower_if(cond, then_body, elifs, else_body, span);
            }
            Stmt::For {
                var,
                iter,
                body,
                span,
            } => {
                self.lower_for(var.name, var.span, iter, body, span);
            }
            Stmt::While {
                cond,
                limit,
                limit_span,
                body,
                ..
            } => {
                self.lower_while(cond, &limit, limit_span, body);
            }
            Stmt::Try {
                try_body,
                error_type,
                binding,
                except_body,
                span,
            } => {
                self.lower_try(try_body, error_type, binding, except_body, span);
            }
        }
    }

    fn lower_if(
        &mut self,
        cond: ExprId,
        then_body: crate::ast::IdRange,
        elifs: crate::ast::IdRange,
        else_body: Option<crate::ast::IdRange>,
        span: Span,
    ) {
        let Some((cond_slot, cond_ty)) = self.lower_expr(cond, Some(TypeTable::BOOL)) else {
            return;
        };
        if cond_ty != TypeTable::BOOL {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0204,
                span,
                "if condition must be Bool",
            ));
            return;
        }
        let then_b = self.new_block();
        let mut next_b = self.new_block();
        let join_b = self.new_block();
        let mut any_falls_through = false;

        self.set_term(PirTerm::Branch {
            cond: cond_slot,
            yes: then_b,
            no: next_b,
        });

        // then
        self.switch_to(then_b);
        self.scopes.push(HashMap::new());
        let then_stmts = &self.arena.stmt_lists[then_body.as_range()];
        self.lower_stmt_list(then_stmts);
        self.scopes.pop();
        if !self.terminated {
            any_falls_through = true;
            self.set_term(PirTerm::Jump(join_b));
        }

        // elifs
        let elif_list = self.arena.elifs[elifs.as_range()].to_vec();
        for eb in elif_list {
            self.switch_to(next_b);
            let Some((ec_slot, ec_ty)) = self.lower_expr(eb.cond, Some(TypeTable::BOOL)) else {
                return;
            };
            if ec_ty != TypeTable::BOOL {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0204,
                    eb.span,
                    "elif condition must be Bool",
                ));
                return;
            }
            let e_then = self.new_block();
            next_b = self.new_block();
            self.set_term(PirTerm::Branch {
                cond: ec_slot,
                yes: e_then,
                no: next_b,
            });

            self.switch_to(e_then);
            self.scopes.push(HashMap::new());
            let e_stmts = &self.arena.stmt_lists[eb.body.as_range()];
            self.lower_stmt_list(e_stmts);
            self.scopes.pop();
            if !self.terminated {
                any_falls_through = true;
                self.set_term(PirTerm::Jump(join_b));
            }
        }

        // else
        self.switch_to(next_b);
        if let Some(eb) = else_body {
            self.scopes.push(HashMap::new());
            let else_stmts = &self.arena.stmt_lists[eb.as_range()];
            self.lower_stmt_list(else_stmts);
            self.scopes.pop();
            if !self.terminated {
                any_falls_through = true;
                self.set_term(PirTerm::Jump(join_b));
            }
        } else {
            any_falls_through = true;
            self.set_term(PirTerm::Jump(join_b));
        }

        if any_falls_through {
            self.switch_to(join_b);
        } else {
            // All branches terminated (e.g. returned or raised)
            self.terminated = true;
        }
    }

    fn lower_while(
        &mut self,
        cond: ExprId,
        limit_str: &str,
        limit_span: Span,
        body: crate::ast::IdRange,
    ) {
        let cleaned: String = limit_str.chars().filter(|&c| c != '_').collect();
        let limit = match cleaned.parse::<u64>() {
            Ok(v) if v >= 1 && v <= self.opts.runtime_limits.max_loop_iterations => v,
            _ => {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0306,
                    limit_span,
                    format!(
                        "while limit must be between 1 and {}",
                        self.opts.runtime_limits.max_loop_iterations
                    ),
                ));
                return;
            }
        };

        let loop_id = LoopId(self.next_loop_id);
        self.next_loop_id += 1;

        let header_b = self.new_block();
        let body_b = self.new_block();
        let exit_b = self.new_block();

        self.emit(PirOp::LoopReset { loop_id });
        self.set_term(PirTerm::Jump(header_b));

        self.switch_to(header_b);
        let Some((cond_slot, cond_ty)) = self.lower_expr(cond, Some(TypeTable::BOOL)) else {
            return;
        };
        if cond_ty != TypeTable::BOOL {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0204,
                limit_span,
                "while condition must be Bool",
            ));
            return;
        }
        self.set_term(PirTerm::Branch {
            cond: cond_slot,
            yes: body_b,
            no: exit_b,
        });

        self.switch_to(body_b);
        self.emit(PirOp::LoopTick { loop_id, limit });
        self.emit(PirOp::FuelCheck);
        self.loop_stack.push(LoopTargets {
            break_block: exit_b,
            continue_block: header_b,
        });
        self.scopes.push(HashMap::new());
        let stmts = &self.arena.stmt_lists[body.as_range()];
        self.lower_stmt_list(stmts);
        self.scopes.pop();
        self.loop_stack.pop();
        if !self.terminated {
            self.set_term(PirTerm::Jump(header_b));
        }

        self.switch_to(exit_b);
    }

    fn lower_for(
        &mut self,
        var_name: String,
        var_span: Span,
        iter: ExprId,
        body: crate::ast::IdRange,
        span: Span,
    ) {
        let Some((list_slot, list_ty)) = self.lower_expr(iter, None) else {
            return;
        };
        let elem_ty = match self.types.get(list_ty) {
            Some(TypeKind::List(elem)) => elem,
            _ => {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0204,
                    span,
                    "for loop iterable must be List[T] or range(start, stop)",
                ));
                return;
            }
        };

        let loop_id = LoopId(self.next_loop_id);
        self.next_loop_id += 1;

        let idx_slot = self.alloc_slot(TypeTable::INT);
        let len_slot = self.alloc_slot(TypeTable::INT);
        let zero_c = self.add_const(PirConst::Int(0));
        let one_c = self.add_const(PirConst::Int(1));
        let one_slot = self.alloc_slot(TypeTable::INT);

        self.emit(PirOp::Const {
            dst: idx_slot,
            const_id: zero_c,
        });
        self.emit(PirOp::Const {
            dst: one_slot,
            const_id: one_c,
        });
        self.emit(PirOp::ListLen {
            dst: len_slot,
            list: list_slot,
        });
        self.emit(PirOp::LoopReset { loop_id });

        let header_b = self.new_block();
        let body_b = self.new_block();
        let step_b = self.new_block();
        let exit_b = self.new_block();

        self.set_term(PirTerm::Jump(header_b));

        self.switch_to(header_b);
        let cond_slot = self.alloc_slot(TypeTable::BOOL);
        self.emit(PirOp::CheckedBin {
            dst: cond_slot,
            op: BinOp::Lt,
            lhs: idx_slot,
            rhs: len_slot,
        });
        self.set_term(PirTerm::Branch {
            cond: cond_slot,
            yes: body_b,
            no: exit_b,
        });

        self.switch_to(body_b);
        self.emit(PirOp::LoopTick {
            loop_id,
            limit: self.opts.runtime_limits.max_loop_iterations,
        });
        self.emit(PirOp::FuelCheck);

        self.scopes.push(HashMap::new());
        let Some(var_slot) = self.declare_local(&var_name, var_span, elem_ty, false) else {
            self.scopes.pop();
            return;
        };
        self.emit(PirOp::ListGet {
            dst: var_slot,
            list: list_slot,
            index: idx_slot,
        });

        self.loop_stack.push(LoopTargets {
            break_block: exit_b,
            continue_block: step_b,
        });
        let stmts = &self.arena.stmt_lists[body.as_range()];
        self.lower_stmt_list(stmts);
        self.loop_stack.pop();
        self.scopes.pop();
        if !self.terminated {
            self.set_term(PirTerm::Jump(step_b));
        }

        self.switch_to(step_b);
        let next_idx = self.alloc_slot(TypeTable::INT);
        self.emit(PirOp::CheckedBin {
            dst: next_idx,
            op: BinOp::Add,
            lhs: idx_slot,
            rhs: one_slot,
        });
        self.emit(PirOp::Copy {
            dst: idx_slot,
            src: next_idx,
        });
        self.set_term(PirTerm::Jump(header_b));

        self.switch_to(exit_b);
    }

    fn lower_try(
        &mut self,
        try_body: crate::ast::IdRange,
        error_type: crate::ast::SpannedIdent,
        binding: crate::ast::SpannedIdent,
        except_body: crate::ast::IdRange,
        span: Span,
    ) {
        if self.sig.declared_effect != EffectKind::Pure {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0303,
                span,
                "try ... except UserError is permitted only in PURE routines",
            ));
            return;
        }
        if error_type.name != "UserError" {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0210,
                error_type.span,
                "only 'UserError' may be caught in except clauses",
            ));
            return;
        }

        let try_start = self.new_block();
        let handler_b = self.new_block();
        let join_b = self.new_block();

        self.set_term(PirTerm::Jump(try_start));

        let block_idx_before = self.blocks.len();
        self.switch_to(try_start);
        self.scopes.push(HashMap::new());
        let try_stmts = &self.arena.stmt_lists[try_body.as_range()];
        self.lower_stmt_list(try_stmts);
        self.scopes.pop();
        let mut try_falls_through = false;
        if !self.terminated {
            try_falls_through = true;
            self.set_term(PirTerm::Jump(join_b));
        }
        let mut try_blocks = vec![try_start];
        for idx in block_idx_before..self.blocks.len() {
            try_blocks.push(BlockId(idx as u32));
        }

        self.switch_to(handler_b);
        self.scopes.push(HashMap::new());
        let Some(err_slot) =
            self.declare_local(&binding.name, binding.span, TypeTable::ERROR, false)
        else {
            self.scopes.pop();
            return;
        };
        let except_stmts = &self.arena.stmt_lists[except_body.as_range()];
        self.lower_stmt_list(except_stmts);
        self.scopes.pop();
        let mut except_falls_through = false;
        if !self.terminated {
            except_falls_through = true;
            self.set_term(PirTerm::Jump(join_b));
        }

        self.exception_regions.push(ExceptionRegion {
            try_blocks,
            handler_block: handler_b,
            err_slot,
        });

        if try_falls_through || except_falls_through {
            self.switch_to(join_b);
        } else {
            self.terminated = true;
        }
    }

    fn lower_expr(&mut self, eid: ExprId, expected: Option<TyId>) -> Option<(SlotId, TyId)> {
        let expr = self.arena.exprs[eid.0 as usize].clone();
        match expr {
            Expr::Literal { value, span } => match value {
                Literal::Bool(b) => {
                    let cid = self.add_const(PirConst::Bool(b));
                    let dst = self.alloc_slot(TypeTable::BOOL);
                    self.emit(PirOp::Const { dst, const_id: cid });
                    Some((dst, TypeTable::BOOL))
                }
                Literal::Integer(s) => {
                    let cleaned: String = s.chars().filter(|&c| c != '_').collect();
                    let Ok(val) = cleaned.parse::<i64>() else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0211,
                            span,
                            format!("integer literal '{}' out of signed 64-bit range", s),
                        ));
                        return None;
                    };
                    let cid = self.add_const(PirConst::Int(val));
                    let dst = self.alloc_slot(TypeTable::INT);
                    self.emit(PirOp::Const { dst, const_id: cid });
                    Some((dst, TypeTable::INT))
                }
                Literal::Decimal(s) => {
                    let cleaned: String = s.chars().filter(|&c| c != '_').collect();
                    let Ok(dec) = Decimal::parse(&cleaned) else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0211,
                            span,
                            format!("decimal literal '{}' exceeds 38-digit precision/scale", s),
                        ));
                        return None;
                    };
                    let cid = self.add_const(PirConst::Decimal(dec));
                    let dst = self.alloc_slot(TypeTable::DECIMAL);
                    self.emit(PirOp::Const { dst, const_id: cid });
                    Some((dst, TypeTable::DECIMAL))
                }
                Literal::String { value, .. } => {
                    let cid = self.add_const(PirConst::Text(value));
                    let dst = self.alloc_slot(TypeTable::TEXT);
                    self.emit(PirOp::Const { dst, const_id: cid });
                    Some((dst, TypeTable::TEXT))
                }
                Literal::None => {
                    let Some(exp) = expected else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            span,
                            "None literal requires contextual Option[T] type",
                        ));
                        return None;
                    };
                    let Some(TypeKind::Option(inner_ty)) = self.types.get(exp) else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            span,
                            format!(
                                "None literal requires Option[T], found {}",
                                self.types.display_name(exp)
                            ),
                        ));
                        return None;
                    };
                    let dst = self.alloc_slot(exp);
                    self.emit(PirOp::OptionNone { dst, inner_ty });
                    Some((dst, exp))
                }
            },
            Expr::Ident { ident } => {
                if let Some(b) = self.lookup_var(&ident.name) {
                    Some((b.slot, b.ty))
                } else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0202,
                        ident.span,
                        format!("undeclared identifier '{}'", ident.name),
                    ));
                    None
                }
            }
            Expr::Unary { op, operand, span } => {
                // Special case: -9223372036854775808 (i64::MIN literal)
                if op == UnaryOp::Neg {
                    if let Expr::Literal {
                        value: Literal::Integer(ref s),
                        ..
                    } = self.arena.exprs[operand.0 as usize]
                    {
                        let cleaned: String = s.chars().filter(|&c| c != '_').collect();
                        if cleaned == "9223372036854775808" {
                            let cid = self.add_const(PirConst::Int(i64::MIN));
                            let dst = self.alloc_slot(TypeTable::INT);
                            self.emit(PirOp::Const { dst, const_id: cid });
                            return Some((dst, TypeTable::INT));
                        }
                    }
                }
                let (op_slot, op_ty) = self.lower_expr(operand, expected)?;
                match op {
                    UnaryOp::Not => {
                        if op_ty != TypeTable::BOOL {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                "logical 'not' requires Bool operand",
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(TypeTable::BOOL);
                        self.emit(PirOp::Unary {
                            dst,
                            op,
                            operand: op_slot,
                        });
                        Some((dst, TypeTable::BOOL))
                    }
                    UnaryOp::Neg => {
                        if op_ty != TypeTable::INT && op_ty != TypeTable::DECIMAL {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                "unary '-' requires Int or Decimal operand",
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(op_ty);
                        self.emit(PirOp::Unary {
                            dst,
                            op,
                            operand: op_slot,
                        });
                        Some((dst, op_ty))
                    }
                }
            }
            Expr::Binary { op, lhs, rhs, span } => {
                if matches!(op, BinOp::And | BinOp::Or) {
                    return self.lower_short_circuit(op, lhs, rhs, span);
                }
                let (l_slot, l_ty) = self.lower_expr(lhs, None)?;
                let (r_slot, r_ty) = self.lower_expr(rhs, Some(l_ty))?;
                if l_ty != r_ty {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0207,
                        span,
                        format!(
                            "binary operator type mismatch: {} vs {}",
                            self.types.display_name(l_ty),
                            self.types.display_name(r_ty)
                        ),
                    ));
                    return None;
                }
                match op {
                    BinOp::Eq | BinOp::NotEq => {
                        if !self.types.is_eq_comparable(l_ty) {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                format!(
                                    "equality is not supported for type {}",
                                    self.types.display_name(l_ty)
                                ),
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(TypeTable::BOOL);
                        self.emit(PirOp::CheckedBin {
                            dst,
                            op,
                            lhs: l_slot,
                            rhs: r_slot,
                        });
                        Some((dst, TypeTable::BOOL))
                    }
                    BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                        if !self.types.is_orderable(l_ty) {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                format!(
                                    "ordering is not supported for type {}",
                                    self.types.display_name(l_ty)
                                ),
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(TypeTable::BOOL);
                        self.emit(PirOp::CheckedBin {
                            dst,
                            op,
                            lhs: l_slot,
                            rhs: r_slot,
                        });
                        Some((dst, TypeTable::BOOL))
                    }
                    BinOp::Add => {
                        if l_ty != TypeTable::INT
                            && l_ty != TypeTable::DECIMAL
                            && l_ty != TypeTable::TEXT
                        {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                "'+' requires Int, Decimal, or Text operands",
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(l_ty);
                        self.emit(PirOp::CheckedBin {
                            dst,
                            op,
                            lhs: l_slot,
                            rhs: r_slot,
                        });
                        Some((dst, l_ty))
                    }
                    BinOp::Sub | BinOp::Mul => {
                        if l_ty != TypeTable::INT && l_ty != TypeTable::DECIMAL {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                "arithmetic operator requires Int or Decimal operands",
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(l_ty);
                        self.emit(PirOp::CheckedBin {
                            dst,
                            op,
                            lhs: l_slot,
                            rhs: r_slot,
                        });
                        Some((dst, l_ty))
                    }
                    BinOp::Div | BinOp::Mod => {
                        if l_ty != TypeTable::INT {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0207,
                                span,
                                if l_ty == TypeTable::DECIMAL && op == BinOp::Div {
                                    "Decimal '/' is prohibited; use decimal.divide(a, b, scale, mode)"
                                } else {
                                    "'/' and '%' require Int operands"
                                },
                            ));
                            return None;
                        }
                        let dst = self.alloc_slot(TypeTable::INT);
                        self.emit(PirOp::CheckedBin {
                            dst,
                            op,
                            lhs: l_slot,
                            rhs: r_slot,
                        });
                        Some((dst, TypeTable::INT))
                    }
                    BinOp::And | BinOp::Or => unreachable!(),
                }
            }
            Expr::List { items, span } => {
                let item_ids = &self.arena.expr_lists[items.as_range()];
                if item_ids.is_empty() {
                    let Some(exp) = expected else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            span,
                            "empty list '[]' requires contextual List[T] type",
                        ));
                        return None;
                    };
                    let Some(TypeKind::List(elem_ty)) = self.types.get(exp) else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            span,
                            "empty list '[]' requires List[T] context",
                        ));
                        return None;
                    };
                    let dst = self.alloc_slot(exp);
                    self.emit(PirOp::MakeList {
                        dst,
                        elem_ty,
                        items: Vec::new(),
                    });
                    return Some((dst, exp));
                }

                let elem_hint = expected.and_then(|exp| match self.types.get(exp) {
                    Some(TypeKind::List(inner)) => Some(inner),
                    _ => None,
                });
                let mut elem_ty = elem_hint;
                let mut slots = Vec::with_capacity(item_ids.len());
                for &id in item_ids {
                    let (s, ty) = self.lower_expr(id, elem_ty)?;
                    if let Some(et) = elem_ty {
                        if ty != et {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0204,
                                span,
                                "list elements must have homogeneous type",
                            ));
                            return None;
                        }
                    } else {
                        elem_ty = Some(ty);
                    }
                    slots.push(s);
                }
                let et = elem_ty?;
                let list_ty = self.types.intern_list(et);
                let dst = self.alloc_slot(list_ty);
                self.emit(PirOp::MakeList {
                    dst,
                    elem_ty: et,
                    items: slots,
                });
                Some((dst, list_ty))
            }
            Expr::RecordValue { bindings, span } => {
                let Some(exp) = expected else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        span,
                        "record literal requires contextual nominal record type",
                    ));
                    return None;
                };
                let Some(TypeKind::Record(rec_id)) = self.types.get(exp) else {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        span,
                        format!(
                            "record literal requires record type, found {}",
                            self.types.display_name(exp)
                        ),
                    ));
                    return None;
                };
                let rec_fields = self.types.records[rec_id.0 as usize].fields.clone();
                let binding_slice = self.arena.bindings[bindings.as_range()].to_vec();
                let mut provided: HashMap<String, (ExprId, Span)> = HashMap::new();
                for b in binding_slice {
                    if provided
                        .insert(b.name.name.clone(), (b.value, b.span))
                        .is_some()
                    {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0208,
                            b.name.span,
                            format!("duplicate field '{}' in record literal", b.name.name),
                        ));
                        return None;
                    }
                }
                if provided.len() != rec_fields.len() {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0208,
                        span,
                        "record literal must specify exact field set",
                    ));
                    return None;
                }
                let mut ordered_slots = Vec::with_capacity(rec_fields.len());
                for (fname, fty) in &rec_fields {
                    let Some((val_expr, val_span)) = provided.get(fname).copied() else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0208,
                            span,
                            format!("missing field '{}' in record literal", fname),
                        ));
                        return None;
                    };
                    let (vs, vt) = self.lower_expr(val_expr, Some(*fty))?;
                    if vt != *fty {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0204,
                            val_span,
                            format!("field '{}' type mismatch", fname),
                        ));
                        return None;
                    }
                    ordered_slots.push(vs);
                }
                let dst = self.alloc_slot(exp);
                self.emit(PirOp::MakeRecord {
                    dst,
                    record_id: rec_id,
                    fields: ordered_slots,
                });
                Some((dst, exp))
            }
            Expr::FieldAccess { base, field, span } => {
                let (base_slot, base_ty) = self.lower_expr(base, None)?;
                match self.types.get(base_ty) {
                    Some(TypeKind::Record(rec_id)) => {
                        let rec = &self.types.records[rec_id.0 as usize];
                        let Some((idx, (_, fty))) = rec
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, (n, _))| n == &field.name)
                        else {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0202,
                                field.span,
                                format!("record '{}' has no field '{}'", rec.name, field.name),
                            ));
                            return None;
                        };
                        let fty = *fty;
                        let dst = self.alloc_slot(fty);
                        self.emit(PirOp::FieldGet {
                            dst,
                            record: base_slot,
                            field_idx: idx as u32,
                        });
                        Some((dst, fty))
                    }
                    Some(TypeKind::Error) => {
                        let is_message = match field.name.as_str() {
                            "code" => false,
                            "message" => true,
                            _ => {
                                self.diags.push(Diagnostic::error(
                                    DiagnosticCode::VS0202,
                                    field.span,
                                    "Error exposes only '.code' and '.message'",
                                ));
                                return None;
                            }
                        };
                        let dst = self.alloc_slot(TypeTable::TEXT);
                        self.emit(PirOp::ErrorField {
                            dst,
                            err: base_slot,
                            is_message,
                        });
                        Some((dst, TypeTable::TEXT))
                    }
                    _ => {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0207,
                            span,
                            format!(
                                "field access not supported on type {}",
                                self.types.display_name(base_ty)
                            ),
                        ));
                        None
                    }
                }
            }
            Expr::Index { base, index, span } => {
                let (base_slot, base_ty) = self.lower_expr(base, None)?;
                let elem_ty = match self.types.get(base_ty) {
                    Some(TypeKind::List(elem)) => elem,
                    Some(TypeKind::Text) => {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0207,
                            span,
                            "Text indexing is disallowed; use core.len(text)",
                        ));
                        return None;
                    }
                    _ => {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0207,
                            span,
                            "indexing is supported only on List[T]",
                        ));
                        return None;
                    }
                };
                let (idx_slot, idx_ty) = self.lower_expr(index, Some(TypeTable::INT))?;
                if idx_ty != TypeTable::INT {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        span,
                        "list index must have type Int",
                    ));
                    return None;
                }
                let dst = self.alloc_slot(elem_ty);
                self.emit(PirOp::ListGet {
                    dst,
                    list: base_slot,
                    index: idx_slot,
                });
                Some((dst, elem_ty))
            }
            Expr::Call {
                callee,
                type_arg,
                args,
                span,
            } => {
                let segs: Vec<String> = callee
                    .segments
                    .as_range()
                    .map(|i| self.arena.idents[i].name.clone())
                    .collect();
                let arg_ids = self.arena.expr_lists[args.as_range()].to_vec();
                self.lower_call(&segs, type_arg, &arg_ids, expected, span)
            }
        }
    }

    fn lower_short_circuit(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        span: Span,
    ) -> Option<(SlotId, TyId)> {
        let (l_slot, l_ty) = self.lower_expr(lhs, Some(TypeTable::BOOL))?;
        if l_ty != TypeTable::BOOL {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0207,
                span,
                "logical operator requires Bool operands",
            ));
            return None;
        }
        let dst = self.alloc_slot(TypeTable::BOOL);
        let rhs_b = self.new_block();
        let short_b = self.new_block();
        let join_b = self.new_block();

        match op {
            BinOp::And => {
                self.set_term(PirTerm::Branch {
                    cond: l_slot,
                    yes: rhs_b,
                    no: short_b,
                });
                self.switch_to(short_b);
                let false_c = self.add_const(PirConst::Bool(false));
                self.emit(PirOp::Const {
                    dst,
                    const_id: false_c,
                });
                self.set_term(PirTerm::Jump(join_b));
            }
            BinOp::Or => {
                self.set_term(PirTerm::Branch {
                    cond: l_slot,
                    yes: short_b,
                    no: rhs_b,
                });
                self.switch_to(short_b);
                let true_c = self.add_const(PirConst::Bool(true));
                self.emit(PirOp::Const {
                    dst,
                    const_id: true_c,
                });
                self.set_term(PirTerm::Jump(join_b));
            }
            _ => unreachable!(),
        }

        self.switch_to(rhs_b);
        let (r_slot, r_ty) = self.lower_expr(rhs, Some(TypeTable::BOOL))?;
        if r_ty != TypeTable::BOOL {
            self.diags.push(Diagnostic::error(
                DiagnosticCode::VS0207,
                span,
                "logical operator requires Bool operands",
            ));
            return None;
        }
        self.emit(PirOp::Copy { dst, src: r_slot });
        self.set_term(PirTerm::Jump(join_b));

        self.switch_to(join_b);
        Some((dst, TypeTable::BOOL))
    }

    fn lower_call(
        &mut self,
        segs: &[String],
        type_arg: Option<TypeId>,
        arg_ids: &[ExprId],
        expected: Option<TyId>,
        span: Span,
    ) -> Option<(SlotId, TyId)> {
        if segs.len() == 1 && segs[0] == "range" {
            if type_arg.is_some() || arg_ids.len() != 2 {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0209,
                    span,
                    "range(start: Int, stop: Int) expects 2 arguments and no type argument",
                ));
                return None;
            }
            let (s_slot, s_ty) = self.lower_expr(arg_ids[0], Some(TypeTable::INT))?;
            let (e_slot, e_ty) = self.lower_expr(arg_ids[1], Some(TypeTable::INT))?;
            if s_ty != TypeTable::INT || e_ty != TypeTable::INT {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0209,
                    span,
                    "range bounds must have type Int",
                ));
                return None;
            }
            let list_int = self.types.intern_list(TypeTable::INT);
            let dst = self.alloc_slot(list_int);
            self.emit(PirOp::Range {
                dst,
                start: s_slot,
                stop: e_slot,
            });
            return Some((dst, list_int));
        }

        if segs.len() == 2 && segs[0] == "core" {
            if type_arg.is_some() {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0209,
                    span,
                    "core intrinsics do not accept type arguments",
                ));
                return None;
            }
            match segs[1].as_str() {
                "len" => {
                    if arg_ids.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.len expects 1 argument",
                        ));
                        return None;
                    }
                    let (a_slot, a_ty) = self.lower_expr(arg_ids[0], None)?;
                    let dst = self.alloc_slot(TypeTable::INT);
                    match self.types.get(a_ty) {
                        Some(TypeKind::List(_)) => self.emit(PirOp::ListLen { dst, list: a_slot }),
                        Some(TypeKind::Text) => self.emit(PirOp::TextLen { dst, text: a_slot }),
                        _ => {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0209,
                                span,
                                "core.len expects List[T] or Text",
                            ));
                            return None;
                        }
                    }
                    return Some((dst, TypeTable::INT));
                }
                "some" => {
                    if arg_ids.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.some expects 1 argument",
                        ));
                        return None;
                    }
                    let inner_hint = expected.and_then(|e| match self.types.get(e) {
                        Some(TypeKind::Option(inner)) => Some(inner),
                        _ => None,
                    });
                    let (v_slot, v_ty) = self.lower_expr(arg_ids[0], inner_hint)?;
                    if v_ty == TypeTable::UNIT || v_ty == TypeTable::ERROR {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.some cannot wrap Unit or Error",
                        ));
                        return None;
                    }
                    let opt_ty = self.types.intern_option(v_ty);
                    let dst = self.alloc_slot(opt_ty);
                    self.emit(PirOp::OptionSome { dst, val: v_slot });
                    return Some((dst, opt_ty));
                }
                "require" => {
                    if arg_ids.len() != 1 && arg_ids.len() != 2 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.require expects (Option[T]) or (Option[T], Text)",
                        ));
                        return None;
                    }
                    let opt_hint = expected.map(|e| self.types.intern_option(e));
                    let (o_slot, o_ty) = self.lower_expr(arg_ids[0], opt_hint)?;
                    let Some(TypeKind::Option(inner_ty)) = self.types.get(o_ty) else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.require first argument must be Option[T]",
                        ));
                        return None;
                    };
                    let msg_slot = if arg_ids.len() == 2 {
                        let (ms, mt) = self.lower_expr(arg_ids[1], Some(TypeTable::TEXT))?;
                        if mt != TypeTable::TEXT {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0209,
                                span,
                                "core.require second argument must be Text",
                            ));
                            return None;
                        }
                        Some(ms)
                    } else {
                        None
                    };
                    let dst = self.alloc_slot(inner_ty);
                    self.emit(PirOp::OptionRequire {
                        dst,
                        opt: o_slot,
                        msg: msg_slot,
                    });
                    return Some((dst, inner_ty));
                }
                "or_else" => {
                    if arg_ids.len() != 2 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.or_else expects 2 arguments (Option[T], T)",
                        ));
                        return None;
                    }
                    let opt_hint = expected.map(|e| self.types.intern_option(e));
                    let (o_slot, o_ty) = self.lower_expr(arg_ids[0], opt_hint)?;
                    let Some(TypeKind::Option(inner_ty)) = self.types.get(o_ty) else {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.or_else first argument must be Option[T]",
                        ));
                        return None;
                    };
                    let (d_slot, d_ty) = self.lower_expr(arg_ids[1], Some(inner_ty))?;
                    if d_ty != inner_ty {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "core.or_else default type must match Option[T] inner type",
                        ));
                        return None;
                    }
                    let dst = self.alloc_slot(inner_ty);
                    self.emit(PirOp::OptionOrElse {
                        dst,
                        opt: o_slot,
                        default: d_slot,
                    });
                    return Some((dst, inner_ty));
                }
                _ => {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0202,
                        span,
                        format!("unknown core intrinsic 'core.{}'", segs[1]),
                    ));
                    return None;
                }
            }
        }

        if segs.len() == 2 && segs[0] == "decimal" {
            if type_arg.is_some() {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0209,
                    span,
                    "decimal intrinsics do not accept type arguments",
                ));
                return None;
            }
            match segs[1].as_str() {
                "from_int" => {
                    if arg_ids.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "decimal.from_int expects 1 Int argument",
                        ));
                        return None;
                    }
                    let (v_slot, v_ty) = self.lower_expr(arg_ids[0], Some(TypeTable::INT))?;
                    if v_ty != TypeTable::INT {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "decimal.from_int argument must be Int",
                        ));
                        return None;
                    }
                    let dst = self.alloc_slot(TypeTable::DECIMAL);
                    self.emit(PirOp::DecimalFromInt { dst, val: v_slot });
                    return Some((dst, TypeTable::DECIMAL));
                }
                "divide" => {
                    if arg_ids.len() != 4 {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "decimal.divide expects (Decimal, Decimal, Int, Text)",
                        ));
                        return None;
                    }
                    let (l_slot, l_ty) = self.lower_expr(arg_ids[0], Some(TypeTable::DECIMAL))?;
                    let (r_slot, r_ty) = self.lower_expr(arg_ids[1], Some(TypeTable::DECIMAL))?;
                    let (s_slot, s_ty) = self.lower_expr(arg_ids[2], Some(TypeTable::INT))?;
                    if l_ty != TypeTable::DECIMAL
                        || r_ty != TypeTable::DECIMAL
                        || s_ty != TypeTable::INT
                    {
                        self.diags.push(Diagnostic::error(
                            DiagnosticCode::VS0209,
                            span,
                            "decimal.divide argument type mismatch",
                        ));
                        return None;
                    }
                    let mode = match &self.arena.exprs[arg_ids[3].0 as usize] {
                        Expr::Literal {
                            value:
                                Literal::String {
                                    value,
                                    is_template: false,
                                },
                            ..
                        } => match value.as_str() {
                            "HALF_EVEN" => RoundingMode::HalfEven,
                            "HALF_UP" => RoundingMode::HalfUp,
                            "DOWN" => RoundingMode::Down,
                            _ => {
                                self.diags.push(Diagnostic::error(
                                    DiagnosticCode::VS0209,
                                    span,
                                    "decimal.divide rounding mode must be \"HALF_EVEN\", \"HALF_UP\", or \"DOWN\"",
                                ));
                                return None;
                            }
                        },
                        _ => {
                            self.diags.push(Diagnostic::error(
                                DiagnosticCode::VS0209,
                                span,
                                "decimal.divide rounding mode must be a constant Text literal",
                            ));
                            return None;
                        }
                    };
                    let dst = self.alloc_slot(TypeTable::DECIMAL);
                    self.emit(PirOp::DecimalDivide {
                        dst,
                        lhs: l_slot,
                        rhs: r_slot,
                        scale: s_slot,
                        mode,
                    });
                    return Some((dst, TypeTable::DECIMAL));
                }
                _ => {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0202,
                        span,
                        format!("unknown decimal intrinsic 'decimal.{}'", segs[1]),
                    ));
                    return None;
                }
            }
        }

        // Database intrinsics (recognized for effect checking; unsupported in EP03-B pure runtime)
        if segs.len() == 2 && (segs[0] == "sql" || segs[0] == "vartaql") {
            let eff = match segs[1].as_str() {
                "query" => EffectKind::Read,
                "exec" => EffectKind::Write,
                _ => {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0202,
                        span,
                        format!("unknown database intrinsic '{}.{}'", segs[0], segs[1]),
                    ));
                    return None;
                }
            };
            self.direct_effect = max_effect(self.direct_effect, eff);
            if effect_rank(eff) > effect_rank(self.sig.declared_effect) {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0301,
                    span,
                    format!(
                        "{}.{} requires {:?} effect, but routine '{}' is {:?}",
                        segs[0], segs[1], eff, self.sig.name, self.sig.declared_effect
                    ),
                ));
                return None;
            }
            // Defer EP03-B pure-only rejection (VS0304) to verify_pir_pure after
            // Pass 3 transitive effect-lattice checks (VS0301) complete.
            let dst = self.alloc_slot(TypeTable::INT);
            self.emit(PirOp::Query {
                dst,
                query_id: 0,
                bindings: Vec::new(),
            });
            return Some((dst, TypeTable::INT));
        }

        // User-defined routine call
        if segs.len() == 1 && type_arg.is_none() {
            let Some(callee_sig) = self.routine_map.get(&segs[0]).cloned() else {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0202,
                    span,
                    format!("undeclared routine '{}'", segs[0]),
                ));
                return None;
            };
            if arg_ids.len() != callee_sig.params.len() {
                self.diags.push(Diagnostic::error(
                    DiagnosticCode::VS0209,
                    span,
                    format!(
                        "routine '{}' expects {} arguments, found {}",
                        callee_sig.name,
                        callee_sig.params.len(),
                        arg_ids.len()
                    ),
                ));
                return None;
            }
            let mut arg_slots = Vec::with_capacity(arg_ids.len());
            for (arg_id, (_, expected_ty)) in arg_ids.iter().zip(callee_sig.params.iter()) {
                let (aslot, aty) = self.lower_expr(*arg_id, Some(*expected_ty))?;
                if aty != *expected_ty {
                    self.diags.push(Diagnostic::error(
                        DiagnosticCode::VS0204,
                        span,
                        format!(
                            "argument type mismatch calling '{}': expected {}, found {}",
                            callee_sig.name,
                            self.types.display_name(*expected_ty),
                            self.types.display_name(aty)
                        ),
                    ));
                    return None;
                }
                arg_slots.push(aslot);
            }
            self.callees.push((callee_sig.id, span));
            let dst = if callee_sig.return_type == TypeTable::UNIT {
                None
            } else {
                Some(self.alloc_slot(callee_sig.return_type))
            };
            self.emit(PirOp::Call {
                dst,
                routine: callee_sig.id,
                args: arg_slots,
            });
            return if let Some(d) = dst {
                Some((d, callee_sig.return_type))
            } else {
                let unit_c = self.add_const(PirConst::Unit);
                let u_slot = self.alloc_slot(TypeTable::UNIT);
                self.emit(PirOp::Const {
                    dst: u_slot,
                    const_id: unit_c,
                });
                Some((u_slot, TypeTable::UNIT))
            };
        }

        self.diags.push(Diagnostic::error(
            DiagnosticCode::VS0202,
            span,
            format!("undeclared routine '{}'", segs.join(".")),
        ));
        None
    }
}

/// Conservative constant folding on PIR (`VST-C08`).
///
/// Only folds pure constant operations that succeed without overflow or
/// division by zero, preserving exact trap semantics, short-circuiting,
/// `LoopTick`, and `FuelCheck`.
pub fn optimize_pir(module: &mut PirModule) {
    let mut consts = std::mem::take(&mut module.consts);
    for routine in &mut module.routines {
        for block in &mut routine.blocks {
            // Simple local constant map within a single basic block
            let mut known: HashMap<SlotId, PirConst> = HashMap::new();
            for op in &mut block.ops {
                match op {
                    PirOp::Const { dst, const_id } => {
                        if let Some(c) = consts.get(const_id.0 as usize).cloned() {
                            known.insert(*dst, c);
                        }
                    }
                    PirOp::Copy { dst, src } => {
                        if let Some(c) = known.get(src).cloned() {
                            known.insert(*dst, c);
                        } else {
                            known.remove(dst);
                        }
                    }
                    PirOp::Unary {
                        dst,
                        op: uop,
                        operand,
                    } => {
                        if let Some(c) = known.get(operand).cloned() {
                            if let Some(folded) = eval_const_unary(*uop, &c) {
                                let cid = intern_const(&mut consts, folded.clone());
                                let d = *dst;
                                *op = PirOp::Const {
                                    dst: d,
                                    const_id: cid,
                                };
                                known.insert(d, folded);
                                continue;
                            }
                        }
                        known.remove(dst);
                    }
                    PirOp::CheckedBin {
                        dst,
                        op: bop,
                        lhs,
                        rhs,
                    } => {
                        if let (Some(lc), Some(rc)) = (known.get(lhs), known.get(rhs)) {
                            if let Some(folded) = eval_const_bin(*bop, lc, rc) {
                                let cid = intern_const(&mut consts, folded.clone());
                                let d = *dst;
                                *op = PirOp::Const {
                                    dst: d,
                                    const_id: cid,
                                };
                                known.insert(d, folded);
                                continue;
                            }
                        }
                        known.remove(dst);
                    }
                    PirOp::FuelCheck | PirOp::LoopReset { .. } | PirOp::LoopTick { .. } => {}
                    _ => {
                        // Invalidate dst if any other op writes a slot
                        if let Some(d) = op_dst(op) {
                            known.remove(&d);
                        }
                    }
                }
            }
        }
    }
    module.consts = consts;
}

fn op_dst(op: &PirOp) -> Option<SlotId> {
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

fn intern_const(consts: &mut Vec<PirConst>, c: PirConst) -> ConstId {
    if let Some(pos) = consts.iter().position(|existing| *existing == c) {
        return ConstId(u32::try_from(pos).unwrap_or(u32::MAX));
    }
    let id = ConstId(u32::try_from(consts.len()).unwrap_or(u32::MAX));
    consts.push(c);
    id
}

fn eval_const_unary(op: UnaryOp, c: &PirConst) -> Option<PirConst> {
    match (op, c) {
        (UnaryOp::Not, PirConst::Bool(b)) => Some(PirConst::Bool(!b)),
        (UnaryOp::Neg, PirConst::Int(i)) => i.checked_neg().map(PirConst::Int),
        (UnaryOp::Neg, PirConst::Decimal(d)) => d
            .mantissa()
            .checked_neg()
            .and_then(|m| Decimal::new(m, d.scale()).ok())
            .map(PirConst::Decimal),
        _ => None,
    }
}

fn eval_const_bin(op: BinOp, l: &PirConst, r: &PirConst) -> Option<PirConst> {
    match (l, r) {
        (PirConst::Int(a), PirConst::Int(b)) => match op {
            BinOp::Add => a.checked_add(*b).map(PirConst::Int),
            BinOp::Sub => a.checked_sub(*b).map(PirConst::Int),
            BinOp::Mul => a.checked_mul(*b).map(PirConst::Int),
            BinOp::Div => a.checked_div(*b).map(PirConst::Int),
            BinOp::Mod => a.checked_rem(*b).map(PirConst::Int),
            BinOp::Eq => Some(PirConst::Bool(a == b)),
            BinOp::NotEq => Some(PirConst::Bool(a != b)),
            BinOp::Lt => Some(PirConst::Bool(a < b)),
            BinOp::LtEq => Some(PirConst::Bool(a <= b)),
            BinOp::Gt => Some(PirConst::Bool(a > b)),
            BinOp::GtEq => Some(PirConst::Bool(a >= b)),
            _ => None,
        },
        (PirConst::Decimal(a), PirConst::Decimal(b)) => match op {
            BinOp::Add => a.checked_add(*b).ok().map(PirConst::Decimal),
            BinOp::Sub => a.checked_sub(*b).ok().map(PirConst::Decimal),
            BinOp::Mul => a.checked_mul(*b).ok().map(PirConst::Decimal),
            BinOp::Eq => Some(PirConst::Bool(a == b)),
            BinOp::NotEq => Some(PirConst::Bool(a != b)),
            BinOp::Lt => Some(PirConst::Bool(a < b)),
            BinOp::LtEq => Some(PirConst::Bool(a <= b)),
            BinOp::Gt => Some(PirConst::Bool(a > b)),
            BinOp::GtEq => Some(PirConst::Bool(a >= b)),
            _ => None,
        },
        (PirConst::Bool(a), PirConst::Bool(b)) => match op {
            BinOp::Eq => Some(PirConst::Bool(a == b)),
            BinOp::NotEq => Some(PirConst::Bool(a != b)),
            _ => None,
        },
        _ => None,
    }
}
