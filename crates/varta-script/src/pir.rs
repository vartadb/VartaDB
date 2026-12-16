use serde::{Deserialize, Serialize};
use varta_types::{Decimal, RoundingMode};

use crate::ast::{BinOp, EffectKind, UnaryOp};
use crate::diag::{Diagnostic, DiagnosticCode, Span};
use crate::limits::CompilerLimits;
use crate::types::{RecordDef, RecordId, TyId, TypeKind, TypeTable};

/// Magic header for encoded PIR payloads.
pub const PIR_MAGIC: [u8; 4] = *b"VPIR";
/// Current PIR format version.
pub const PIR_FORMAT_VERSION: u16 = 1;

/// Slot index within a [`PirRoutine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SlotId(pub u32);

/// Basic block index within a [`PirRoutine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlockId(pub u32);

/// Routine index within a [`PirModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoutineId(pub u32);

/// Constant pool index within a [`PirModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConstId(pub u32);

/// UserError metadata index within a [`PirModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UserErrorId(pub u32);

/// Per-routine loop identifier for bounded loop iteration tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoopId(pub u32);

/// Unified non-resettable execution budgets for the VartaScript pure interpreter
/// (`VS-LANG-001` §12, `VS-ARCH-001` §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLimits {
    /// Total execution fuel across all operations and terminators (default: 1,000,000).
    pub max_fuel: u64,
    /// Maximum live VM value memory in bytes (default: 16 MiB).
    pub max_memory_bytes: usize,
    /// Maximum active call stack depth (default: 32).
    pub max_call_depth: usize,
    /// Maximum iterations per loop execution (default: 10,000).
    pub max_loop_iterations: u64,
    /// Maximum elements in a `List[T]` (default: 10,000).
    pub max_list_len: usize,
    /// Maximum byte length of a `Text` value (default: 256 KiB).
    pub max_string_bytes: usize,
    /// Wall-clock deadline in milliseconds (default: 5,000 ms).
    pub max_deadline_ms: u64,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            max_fuel: 1_000_000,
            max_memory_bytes: 16 * 1024 * 1024,
            max_call_depth: 32,
            max_loop_iterations: 10_000,
            max_list_len: 10_000,
            max_string_bytes: 256 * 1024,
            max_deadline_ms: 5_000,
        }
    }
}

/// Constant pool entry in [`PirModule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PirConst {
    Bool(bool),
    Int(i64),
    Decimal(Decimal),
    Text(String),
    Unit,
}

impl PirConst {
    /// Returns the primitive [`TyId`] of this constant.
    #[must_use]
    pub const fn ty(&self) -> TyId {
        match self {
            Self::Bool(_) => TypeTable::BOOL,
            Self::Int(_) => TypeTable::INT,
            Self::Decimal(_) => TypeTable::DECIMAL,
            Self::Text(_) => TypeTable::TEXT,
            Self::Unit => TypeTable::UNIT,
        }
    }
}

/// Static `raise error(code, message)` metadata entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PirUserError {
    pub code: String,
    pub message: String,
}

/// Structured `try ... except UserError as e` region within a [`PirRoutine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionRegion {
    pub try_blocks: Vec<BlockId>,
    pub handler_block: BlockId,
    pub err_slot: SlotId,
}

/// Verified Typed Procedural IR (PIR) module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PirModule {
    pub version: u16,
    pub module_name: String,
    pub types: TypeTable,
    pub consts: Vec<PirConst>,
    pub user_errors: Vec<PirUserError>,
    pub routines: Vec<PirRoutine>,
}

/// Typed PIR routine with explicit slots, basic blocks, and exception regions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PirRoutine {
    pub name: String,
    pub param_count: u32,
    pub return_type: TyId,
    pub declared_effect: EffectKind,
    pub inferred_effect: EffectKind,
    pub slots: Vec<TyId>,
    pub blocks: Vec<PirBlock>,
    pub exception_regions: Vec<ExceptionRegion>,
}

/// Basic block in [`PirRoutine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PirBlock {
    pub ops: Vec<PirOp>,
    pub term: PirTerm,
}

/// Typed PIR operations (`VS-ARCH-001` §5.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PirOp {
    Const {
        dst: SlotId,
        const_id: ConstId,
    },
    Copy {
        dst: SlotId,
        src: SlotId,
    },
    Unary {
        dst: SlotId,
        op: UnaryOp,
        operand: SlotId,
    },
    CheckedBin {
        dst: SlotId,
        op: BinOp,
        lhs: SlotId,
        rhs: SlotId,
    },
    MakeList {
        dst: SlotId,
        elem_ty: TyId,
        items: Vec<SlotId>,
    },
    ListLen {
        dst: SlotId,
        list: SlotId,
    },
    ListGet {
        dst: SlotId,
        list: SlotId,
        index: SlotId,
    },
    TextLen {
        dst: SlotId,
        text: SlotId,
    },
    Range {
        dst: SlotId,
        start: SlotId,
        stop: SlotId,
    },
    MakeRecord {
        dst: SlotId,
        record_id: RecordId,
        fields: Vec<SlotId>,
    },
    FieldGet {
        dst: SlotId,
        record: SlotId,
        field_idx: u32,
    },
    ErrorField {
        dst: SlotId,
        err: SlotId,
        is_message: bool,
    },
    OptionNone {
        dst: SlotId,
        inner_ty: TyId,
    },
    OptionSome {
        dst: SlotId,
        val: SlotId,
    },
    OptionRequire {
        dst: SlotId,
        opt: SlotId,
        msg: Option<SlotId>,
    },
    OptionOrElse {
        dst: SlotId,
        opt: SlotId,
        default: SlotId,
    },
    DecimalFromInt {
        dst: SlotId,
        val: SlotId,
    },
    DecimalDivide {
        dst: SlotId,
        lhs: SlotId,
        rhs: SlotId,
        scale: SlotId,
        mode: RoundingMode,
    },
    Call {
        dst: Option<SlotId>,
        routine: RoutineId,
        args: Vec<SlotId>,
    },
    FuelCheck,
    LoopReset {
        loop_id: LoopId,
    },
    LoopTick {
        loop_id: LoopId,
        limit: u64,
    },
    /// Database query operation (`EP03-C` gated; explicitly rejected by `EP03-B` pure verifier).
    Query {
        dst: SlotId,
        query_id: u32,
        bindings: Vec<SlotId>,
    },
}

/// Basic block terminators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PirTerm {
    Jump(BlockId),
    Branch {
        cond: SlotId,
        yes: BlockId,
        no: BlockId,
    },
    Return(Option<SlotId>),
    Raise(UserErrorId),
}

// ---------------------------------------------------------------------------
// Fail-closed binary encoder & decoder (for fuzzing and internal serialization)
// ---------------------------------------------------------------------------

/// Encodes a [`PirModule`] into a compact binary payload prefixed with [`PIR_MAGIC`].
#[must_use]
pub fn encode_pir_bytes(module: &PirModule) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&PIR_MAGIC);
    write_u16(&mut out, module.version);
    write_str(&mut out, &module.module_name);

    // TypeTable
    write_u32(&mut out, module.types.types.len() as u32);
    for tk in &module.types.types {
        match tk {
            TypeKind::Bool => out.push(0),
            TypeKind::Int => out.push(1),
            TypeKind::Decimal => out.push(2),
            TypeKind::Text => out.push(3),
            TypeKind::Bytes => out.push(4),
            TypeKind::Date => out.push(5),
            TypeKind::Timestamp => out.push(6),
            TypeKind::Unit => out.push(7),
            TypeKind::Error => out.push(8),
            TypeKind::List(t) => {
                out.push(9);
                write_u32(&mut out, t.0);
            }
            TypeKind::Option(t) => {
                out.push(10);
                write_u32(&mut out, t.0);
            }
            TypeKind::Record(r) => {
                out.push(11);
                write_u32(&mut out, r.0);
            }
        }
    }
    write_u32(&mut out, module.types.records.len() as u32);
    for rec in &module.types.records {
        write_str(&mut out, &rec.name);
        write_u32(&mut out, rec.fields.len() as u32);
        for (fname, fty) in &rec.fields {
            write_str(&mut out, fname);
            write_u32(&mut out, fty.0);
        }
    }

    // Consts
    write_u32(&mut out, module.consts.len() as u32);
    for c in &module.consts {
        match c {
            PirConst::Bool(b) => {
                out.push(0);
                out.push(u8::from(*b));
            }
            PirConst::Int(i) => {
                out.push(1);
                out.extend_from_slice(&i.to_le_bytes());
            }
            PirConst::Decimal(d) => {
                out.push(2);
                out.extend_from_slice(&d.mantissa().to_le_bytes());
                out.push(d.scale());
            }
            PirConst::Text(s) => {
                out.push(3);
                write_str(&mut out, s);
            }
            PirConst::Unit => out.push(4),
        }
    }

    // User errors
    write_u32(&mut out, module.user_errors.len() as u32);
    for ue in &module.user_errors {
        write_str(&mut out, &ue.code);
        write_str(&mut out, &ue.message);
    }

    // Routines
    write_u32(&mut out, module.routines.len() as u32);
    for r in &module.routines {
        write_str(&mut out, &r.name);
        write_u32(&mut out, r.param_count);
        write_u32(&mut out, r.return_type.0);
        out.push(encode_effect(r.declared_effect));
        out.push(encode_effect(r.inferred_effect));
        write_u32(&mut out, r.slots.len() as u32);
        for s in &r.slots {
            write_u32(&mut out, s.0);
        }
        write_u32(&mut out, r.blocks.len() as u32);
        for b in &r.blocks {
            write_u32(&mut out, b.ops.len() as u32);
            for op in &b.ops {
                encode_op(&mut out, op);
            }
            encode_term(&mut out, &b.term);
        }
        write_u32(&mut out, r.exception_regions.len() as u32);
        for er in &r.exception_regions {
            write_u32(&mut out, er.try_blocks.len() as u32);
            for tb in &er.try_blocks {
                write_u32(&mut out, tb.0);
            }
            write_u32(&mut out, er.handler_block.0);
            write_u32(&mut out, er.err_slot.0);
        }
    }

    out
}

/// Decodes a [`PirModule`] from raw bytes, failing closed on any truncation,
/// oversized allocation, or unknown tag.
pub fn decode_pir_bytes(bytes: &[u8], limits: &CompilerLimits) -> Result<PirModule, Diagnostic> {
    if bytes.len() > limits.max_source_bytes {
        return Err(Diagnostic::error(
            DiagnosticCode::VS0401,
            Span::default(),
            "PIR payload exceeds max_source_bytes",
        ));
    }
    let mut r = Reader {
        bytes,
        pos: 0,
        max_items: limits.max_ast_nodes,
        max_str: limits.max_string_bytes,
    };

    let magic = r.read_bytes(4)?;
    if magic != PIR_MAGIC {
        return Err(r.err("invalid PIR magic header"));
    }
    let version = r.read_u16()?;
    if version != PIR_FORMAT_VERSION {
        return Err(r.err("unsupported PIR format version"));
    }
    let module_name = r.read_str()?;

    // TypeTable
    let type_count = r.read_count()?;
    let mut types = Vec::with_capacity(type_count.min(4096));
    for _ in 0..type_count {
        let tag = r.read_u8()?;
        let tk = match tag {
            0 => TypeKind::Bool,
            1 => TypeKind::Int,
            2 => TypeKind::Decimal,
            3 => TypeKind::Text,
            4 => TypeKind::Bytes,
            5 => TypeKind::Date,
            6 => TypeKind::Timestamp,
            7 => TypeKind::Unit,
            8 => TypeKind::Error,
            9 => TypeKind::List(TyId(r.read_u32()?)),
            10 => TypeKind::Option(TyId(r.read_u32()?)),
            11 => TypeKind::Record(RecordId(r.read_u32()?)),
            _ => return Err(r.err("unknown PIR TypeKind tag")),
        };
        types.push(tk);
    }
    let rec_count = r.read_count()?;
    let mut records = Vec::with_capacity(rec_count.min(1024));
    for _ in 0..rec_count {
        let name = r.read_str()?;
        let fcount = r.read_count()?;
        let mut fields = Vec::with_capacity(fcount.min(256));
        for _ in 0..fcount {
            let fname = r.read_str()?;
            let fty = TyId(r.read_u32()?);
            fields.push((fname, fty));
        }
        records.push(RecordDef { name, fields });
    }

    // Consts
    let const_count = r.read_count()?;
    let mut consts = Vec::with_capacity(const_count.min(4096));
    for _ in 0..const_count {
        let tag = r.read_u8()?;
        let c = match tag {
            0 => PirConst::Bool(r.read_u8()? != 0),
            1 => PirConst::Int(r.read_i64()?),
            2 => {
                let mantissa = r.read_i128()?;
                let scale = r.read_u8()?;
                let dec = Decimal::new(mantissa, scale)
                    .map_err(|_| r.err("invalid Decimal constant in PIR"))?;
                PirConst::Decimal(dec)
            }
            3 => PirConst::Text(r.read_str()?),
            4 => PirConst::Unit,
            _ => return Err(r.err("unknown PIR constant tag")),
        };
        consts.push(c);
    }

    // User errors
    let ue_count = r.read_count()?;
    let mut user_errors = Vec::with_capacity(ue_count.min(1024));
    for _ in 0..ue_count {
        let code = r.read_str()?;
        let message = r.read_str()?;
        user_errors.push(PirUserError { code, message });
    }

    // Routines
    let routine_count = r.read_count()?;
    let mut routines = Vec::with_capacity(routine_count.min(1024));
    for _ in 0..routine_count {
        let name = r.read_str()?;
        let param_count = r.read_u32()?;
        let return_type = TyId(r.read_u32()?);
        let declared_effect = decode_effect(r.read_u8()?).ok_or_else(|| r.err("invalid effect"))?;
        let inferred_effect = decode_effect(r.read_u8()?).ok_or_else(|| r.err("invalid effect"))?;

        let slot_count = r.read_count()?;
        let mut slots = Vec::with_capacity(slot_count.min(4096));
        for _ in 0..slot_count {
            slots.push(TyId(r.read_u32()?));
        }

        let block_count = r.read_count()?;
        let mut blocks = Vec::with_capacity(block_count.min(4096));
        for _ in 0..block_count {
            let op_count = r.read_count()?;
            let mut ops = Vec::with_capacity(op_count.min(4096));
            for _ in 0..op_count {
                ops.push(decode_op(&mut r)?);
            }
            let term = decode_term(&mut r)?;
            blocks.push(PirBlock { ops, term });
        }

        let er_count = r.read_count()?;
        let mut exception_regions = Vec::with_capacity(er_count.min(1024));
        for _ in 0..er_count {
            let tb_count = r.read_count()?;
            let mut try_blocks = Vec::with_capacity(tb_count.min(4096));
            for _ in 0..tb_count {
                try_blocks.push(BlockId(r.read_u32()?));
            }
            let handler_block = BlockId(r.read_u32()?);
            let err_slot = SlotId(r.read_u32()?);
            exception_regions.push(ExceptionRegion {
                try_blocks,
                handler_block,
                err_slot,
            });
        }

        routines.push(PirRoutine {
            name,
            param_count,
            return_type,
            declared_effect,
            inferred_effect,
            slots,
            blocks,
            exception_regions,
        });
    }

    if r.pos != r.bytes.len() {
        return Err(r.err("trailing bytes in PIR payload"));
    }

    Ok(PirModule {
        version,
        module_name,
        types: TypeTable { types, records },
        consts,
        user_errors,
        routines,
    })
}

fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    write_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn encode_effect(e: EffectKind) -> u8 {
    match e {
        EffectKind::Pure => 0,
        EffectKind::Read => 1,
        EffectKind::Write => 2,
    }
}

fn decode_effect(b: u8) -> Option<EffectKind> {
    match b {
        0 => Some(EffectKind::Pure),
        1 => Some(EffectKind::Read),
        2 => Some(EffectKind::Write),
        _ => None,
    }
}

fn encode_bin_op(op: BinOp) -> u8 {
    match op {
        BinOp::Or => 0,
        BinOp::And => 1,
        BinOp::Eq => 2,
        BinOp::NotEq => 3,
        BinOp::Lt => 4,
        BinOp::LtEq => 5,
        BinOp::Gt => 6,
        BinOp::GtEq => 7,
        BinOp::Add => 8,
        BinOp::Sub => 9,
        BinOp::Mul => 10,
        BinOp::Div => 11,
        BinOp::Mod => 12,
    }
}

fn decode_bin_op(b: u8) -> Option<BinOp> {
    match b {
        0 => Some(BinOp::Or),
        1 => Some(BinOp::And),
        2 => Some(BinOp::Eq),
        3 => Some(BinOp::NotEq),
        4 => Some(BinOp::Lt),
        5 => Some(BinOp::LtEq),
        6 => Some(BinOp::Gt),
        7 => Some(BinOp::GtEq),
        8 => Some(BinOp::Add),
        9 => Some(BinOp::Sub),
        10 => Some(BinOp::Mul),
        11 => Some(BinOp::Div),
        12 => Some(BinOp::Mod),
        _ => None,
    }
}

fn encode_slot_list(out: &mut Vec<u8>, slots: &[SlotId]) {
    write_u32(out, slots.len() as u32);
    for s in slots {
        write_u32(out, s.0);
    }
}

fn encode_op(out: &mut Vec<u8>, op: &PirOp) {
    match op {
        PirOp::Const { dst, const_id } => {
            out.push(0);
            write_u32(out, dst.0);
            write_u32(out, const_id.0);
        }
        PirOp::Copy { dst, src } => {
            out.push(1);
            write_u32(out, dst.0);
            write_u32(out, src.0);
        }
        PirOp::Unary { dst, op, operand } => {
            out.push(2);
            write_u32(out, dst.0);
            out.push(match op {
                UnaryOp::Not => 0,
                UnaryOp::Neg => 1,
            });
            write_u32(out, operand.0);
        }
        PirOp::CheckedBin { dst, op, lhs, rhs } => {
            out.push(3);
            write_u32(out, dst.0);
            out.push(encode_bin_op(*op));
            write_u32(out, lhs.0);
            write_u32(out, rhs.0);
        }
        PirOp::MakeList {
            dst,
            elem_ty,
            items,
        } => {
            out.push(4);
            write_u32(out, dst.0);
            write_u32(out, elem_ty.0);
            encode_slot_list(out, items);
        }
        PirOp::ListLen { dst, list } => {
            out.push(5);
            write_u32(out, dst.0);
            write_u32(out, list.0);
        }
        PirOp::ListGet { dst, list, index } => {
            out.push(6);
            write_u32(out, dst.0);
            write_u32(out, list.0);
            write_u32(out, index.0);
        }
        PirOp::TextLen { dst, text } => {
            out.push(7);
            write_u32(out, dst.0);
            write_u32(out, text.0);
        }
        PirOp::Range { dst, start, stop } => {
            out.push(8);
            write_u32(out, dst.0);
            write_u32(out, start.0);
            write_u32(out, stop.0);
        }
        PirOp::MakeRecord {
            dst,
            record_id,
            fields,
        } => {
            out.push(9);
            write_u32(out, dst.0);
            write_u32(out, record_id.0);
            encode_slot_list(out, fields);
        }
        PirOp::FieldGet {
            dst,
            record,
            field_idx,
        } => {
            out.push(10);
            write_u32(out, dst.0);
            write_u32(out, record.0);
            write_u32(out, *field_idx);
        }
        PirOp::ErrorField {
            dst,
            err,
            is_message,
        } => {
            out.push(11);
            write_u32(out, dst.0);
            write_u32(out, err.0);
            out.push(u8::from(*is_message));
        }
        PirOp::OptionNone { dst, inner_ty } => {
            out.push(12);
            write_u32(out, dst.0);
            write_u32(out, inner_ty.0);
        }
        PirOp::OptionSome { dst, val } => {
            out.push(13);
            write_u32(out, dst.0);
            write_u32(out, val.0);
        }
        PirOp::OptionRequire { dst, opt, msg } => {
            out.push(14);
            write_u32(out, dst.0);
            write_u32(out, opt.0);
            match msg {
                Some(m) => {
                    out.push(1);
                    write_u32(out, m.0);
                }
                None => out.push(0),
            }
        }
        PirOp::OptionOrElse { dst, opt, default } => {
            out.push(15);
            write_u32(out, dst.0);
            write_u32(out, opt.0);
            write_u32(out, default.0);
        }
        PirOp::DecimalFromInt { dst, val } => {
            out.push(16);
            write_u32(out, dst.0);
            write_u32(out, val.0);
        }
        PirOp::DecimalDivide {
            dst,
            lhs,
            rhs,
            scale,
            mode,
        } => {
            out.push(17);
            write_u32(out, dst.0);
            write_u32(out, lhs.0);
            write_u32(out, rhs.0);
            write_u32(out, scale.0);
            out.push(match mode {
                RoundingMode::HalfEven => 0,
                RoundingMode::HalfUp => 1,
                RoundingMode::Floor => 2,
                RoundingMode::Down => 3,
            });
        }
        PirOp::Call { dst, routine, args } => {
            out.push(18);
            match dst {
                Some(d) => {
                    out.push(1);
                    write_u32(out, d.0);
                }
                None => out.push(0),
            }
            write_u32(out, routine.0);
            encode_slot_list(out, args);
        }
        PirOp::FuelCheck => out.push(19),
        PirOp::LoopReset { loop_id } => {
            out.push(20);
            write_u32(out, loop_id.0);
        }
        PirOp::LoopTick { loop_id, limit } => {
            out.push(21);
            write_u32(out, loop_id.0);
            out.extend_from_slice(&limit.to_le_bytes());
        }
        PirOp::Query {
            dst,
            query_id,
            bindings,
        } => {
            out.push(22);
            write_u32(out, dst.0);
            write_u32(out, *query_id);
            encode_slot_list(out, bindings);
        }
    }
}

fn encode_term(out: &mut Vec<u8>, term: &PirTerm) {
    match term {
        PirTerm::Jump(b) => {
            out.push(0);
            write_u32(out, b.0);
        }
        PirTerm::Branch { cond, yes, no } => {
            out.push(1);
            write_u32(out, cond.0);
            write_u32(out, yes.0);
            write_u32(out, no.0);
        }
        PirTerm::Return(slot) => {
            out.push(2);
            match slot {
                Some(s) => {
                    out.push(1);
                    write_u32(out, s.0);
                }
                None => out.push(0),
            }
        }
        PirTerm::Raise(ue) => {
            out.push(3);
            write_u32(out, ue.0);
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_items: usize,
    max_str: usize,
}

impl<'a> Reader<'a> {
    fn err(&self, msg: &'static str) -> Diagnostic {
        Diagnostic::error(DiagnosticCode::VS0401, Span::default(), msg)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], Diagnostic> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| self.err("PIR offset overflow"))?;
        if end > self.bytes.len() {
            return Err(self.err("unexpected EOF in PIR payload"));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, Diagnostic> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, Diagnostic> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, Diagnostic> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, Diagnostic> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, Diagnostic> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i128(&mut self) -> Result<i128, Diagnostic> {
        let b = self.read_bytes(16)?;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(b);
        Ok(i128::from_le_bytes(arr))
    }

    fn read_count(&mut self) -> Result<usize, Diagnostic> {
        let n = self.read_u32()? as usize;
        if n > self.max_items {
            return Err(self.err("PIR collection count exceeds compiler limit"));
        }
        Ok(n)
    }

    fn read_str(&mut self) -> Result<String, Diagnostic> {
        let len = self.read_u32()? as usize;
        if len > self.max_str {
            return Err(self.err("PIR string exceeds max_string_bytes"));
        }
        let b = self.read_bytes(len)?;
        let s = std::str::from_utf8(b).map_err(|_| self.err("PIR string is not valid UTF-8"))?;
        Ok(s.to_string())
    }

    fn read_slot_list(&mut self) -> Result<Vec<SlotId>, Diagnostic> {
        let n = self.read_count()?;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(SlotId(self.read_u32()?));
        }
        Ok(out)
    }
}

fn decode_op(r: &mut Reader<'_>) -> Result<PirOp, Diagnostic> {
    let tag = r.read_u8()?;
    match tag {
        0 => Ok(PirOp::Const {
            dst: SlotId(r.read_u32()?),
            const_id: ConstId(r.read_u32()?),
        }),
        1 => Ok(PirOp::Copy {
            dst: SlotId(r.read_u32()?),
            src: SlotId(r.read_u32()?),
        }),
        2 => {
            let dst = SlotId(r.read_u32()?);
            let op = match r.read_u8()? {
                0 => UnaryOp::Not,
                1 => UnaryOp::Neg,
                _ => return Err(r.err("unknown PIR UnaryOp tag")),
            };
            let operand = SlotId(r.read_u32()?);
            Ok(PirOp::Unary { dst, op, operand })
        }
        3 => {
            let dst = SlotId(r.read_u32()?);
            let op = decode_bin_op(r.read_u8()?).ok_or_else(|| r.err("unknown PIR BinOp tag"))?;
            let lhs = SlotId(r.read_u32()?);
            let rhs = SlotId(r.read_u32()?);
            Ok(PirOp::CheckedBin { dst, op, lhs, rhs })
        }
        4 => Ok(PirOp::MakeList {
            dst: SlotId(r.read_u32()?),
            elem_ty: TyId(r.read_u32()?),
            items: r.read_slot_list()?,
        }),
        5 => Ok(PirOp::ListLen {
            dst: SlotId(r.read_u32()?),
            list: SlotId(r.read_u32()?),
        }),
        6 => Ok(PirOp::ListGet {
            dst: SlotId(r.read_u32()?),
            list: SlotId(r.read_u32()?),
            index: SlotId(r.read_u32()?),
        }),
        7 => Ok(PirOp::TextLen {
            dst: SlotId(r.read_u32()?),
            text: SlotId(r.read_u32()?),
        }),
        8 => Ok(PirOp::Range {
            dst: SlotId(r.read_u32()?),
            start: SlotId(r.read_u32()?),
            stop: SlotId(r.read_u32()?),
        }),
        9 => Ok(PirOp::MakeRecord {
            dst: SlotId(r.read_u32()?),
            record_id: RecordId(r.read_u32()?),
            fields: r.read_slot_list()?,
        }),
        10 => Ok(PirOp::FieldGet {
            dst: SlotId(r.read_u32()?),
            record: SlotId(r.read_u32()?),
            field_idx: r.read_u32()?,
        }),
        11 => Ok(PirOp::ErrorField {
            dst: SlotId(r.read_u32()?),
            err: SlotId(r.read_u32()?),
            is_message: r.read_u8()? != 0,
        }),
        12 => Ok(PirOp::OptionNone {
            dst: SlotId(r.read_u32()?),
            inner_ty: TyId(r.read_u32()?),
        }),
        13 => Ok(PirOp::OptionSome {
            dst: SlotId(r.read_u32()?),
            val: SlotId(r.read_u32()?),
        }),
        14 => {
            let dst = SlotId(r.read_u32()?);
            let opt = SlotId(r.read_u32()?);
            let msg = match r.read_u8()? {
                0 => None,
                1 => Some(SlotId(r.read_u32()?)),
                _ => return Err(r.err("invalid OptionRequire msg flag")),
            };
            Ok(PirOp::OptionRequire { dst, opt, msg })
        }
        15 => Ok(PirOp::OptionOrElse {
            dst: SlotId(r.read_u32()?),
            opt: SlotId(r.read_u32()?),
            default: SlotId(r.read_u32()?),
        }),
        16 => Ok(PirOp::DecimalFromInt {
            dst: SlotId(r.read_u32()?),
            val: SlotId(r.read_u32()?),
        }),
        17 => {
            let dst = SlotId(r.read_u32()?);
            let lhs = SlotId(r.read_u32()?);
            let rhs = SlotId(r.read_u32()?);
            let scale = SlotId(r.read_u32()?);
            let mode = match r.read_u8()? {
                0 => RoundingMode::HalfEven,
                1 => RoundingMode::HalfUp,
                2 => RoundingMode::Floor,
                3 => RoundingMode::Down,
                _ => return Err(r.err("unknown PIR RoundingMode tag")),
            };
            Ok(PirOp::DecimalDivide {
                dst,
                lhs,
                rhs,
                scale,
                mode,
            })
        }
        18 => {
            let dst = match r.read_u8()? {
                0 => None,
                1 => Some(SlotId(r.read_u32()?)),
                _ => return Err(r.err("invalid Call dst flag")),
            };
            let routine = RoutineId(r.read_u32()?);
            let args = r.read_slot_list()?;
            Ok(PirOp::Call { dst, routine, args })
        }
        19 => Ok(PirOp::FuelCheck),
        20 => Ok(PirOp::LoopReset {
            loop_id: LoopId(r.read_u32()?),
        }),
        21 => Ok(PirOp::LoopTick {
            loop_id: LoopId(r.read_u32()?),
            limit: r.read_u64()?,
        }),
        22 => Ok(PirOp::Query {
            dst: SlotId(r.read_u32()?),
            query_id: r.read_u32()?,
            bindings: r.read_slot_list()?,
        }),
        _ => Err(r.err("unknown PIR op tag")),
    }
}

fn decode_term(r: &mut Reader<'_>) -> Result<PirTerm, Diagnostic> {
    match r.read_u8()? {
        0 => Ok(PirTerm::Jump(BlockId(r.read_u32()?))),
        1 => Ok(PirTerm::Branch {
            cond: SlotId(r.read_u32()?),
            yes: BlockId(r.read_u32()?),
            no: BlockId(r.read_u32()?),
        }),
        2 => {
            let s = match r.read_u8()? {
                0 => None,
                1 => Some(SlotId(r.read_u32()?)),
                _ => return Err(r.err("invalid Return slot flag")),
            };
            Ok(PirTerm::Return(s))
        }
        3 => Ok(PirTerm::Raise(UserErrorId(r.read_u32()?))),
        _ => Err(r.err("unknown PIR terminator tag")),
    }
}
