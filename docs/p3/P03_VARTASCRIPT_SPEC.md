# Track P03 — VartaScript (`EP03`) Language Specification Draft

- **Status:** `PREPARATION_COMPLETE` (`PROPOSED` — `NO EP03 production code implemented`)
- **Branch:** `p3/parallel-prep`
- **Dependencies:** `EP01` (Views), `EP02` (SQL Extensions), VartaScript Spec ADR

## 1. PRD V6 Alignment & Sandbox Guarantees
- **Typed Procedural DSL over `varta-ir`:** Compiles to bounded `IrStatement` / `IrBlock` executed inside the single Rust engine (`Engine` + `SessionTransaction`).
- **Zero Side-Effects / Sandbox:** No filesystem, network, OS process, FFI, or `eval` access. `#![forbid(unsafe_code)]` preserved in interpreter/VM.
- **Resource & Time Bounds:** Mandatory `max_loop_iterations`, `max_call_depth`, `max_script_memory_bytes`, `max_statements_per_call`, and `CancelToken` deadline enforcement.

## 2. Grammar, Types, Control Flow & Transactions
- **Types:** Shares `varta-types` (`Int`, `Float`, `Decimal`, `Bool`, `String`, `Bytes`, `Date`, `Timestamp`, `Object`, `Array`, `Null`, `Missing`).
- **Control Flow:** `let x: Type = ...;`, `if ... else ...`, bounded `for item in <query> { ... }`, `while <cond> limit <N> { ... }`, `fn name(args) -> Type { ... }`.
- **Transaction & Exception Semantics:**
  - `try { ... } catch conflict { retry(max=3); }` or explicit `rollback;` — never swallows `UnknownCommit` or security `Forbidden` errors.
  - Triggers (`EP04`) invoke VartaScript functions with immutable `OLD` / mutable `NEW` bindings inside the atomic commit transaction.
