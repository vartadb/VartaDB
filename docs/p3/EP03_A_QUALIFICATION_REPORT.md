# EP03-A Qualification Report — VartaScript Bounded Lexer & Parser (`varta-script`)

- **Branch:** `p3/ep03-a-parser` (forked from `p3/ep03-vartascript-spec` at `8839f41`)
- **Crate:** `crates/varta-script` (`0.2.0-dev`, `#![forbid(unsafe_code)]`)
- **Scope:** `EP03-A` (`VS01`, `VST-L01..L06`, `VST-S07` parser bounds, `vscript_parser` fuzz target, parser benchmark, PRD V6/V7 boundary reconciliation). `EP03-B..E` and `VartaCache`/`VartaRESP` are **NOT** implemented and remain **NOT AUTHORIZED**.

---

## 1. Implemented Components

- **Source Loader (`crates/varta-script/src/source.rs`):** UTF-8 validation, `256 KiB` default `max_source_bytes` pre-allocation check (`VS0101`/`VS0102`), CRLF -> LF normalization, line/column + valid UTF-8 byte-offset `Span` tracking.
- **Bounded Lexer (`crates/varta-script/src/lexer.rs`):** ASCII `[A-Za-z_][A-Za-z0-9_]*` identifiers, 28 reserved keywords, 4-space indentation (`INDENT`, `DEDENT`, `NEWLINE`, `EOF`), tab rejection outside strings (`VS0104`), balanced `()`/`[]` line continuation, `#` comments, double-quoted strings (`\"`, `\\`, `\n`, `\r`, `\t`, `\u{hex}` scalar-only), triple-quoted `"""..."""` static query template literals, integer literals with `_` separators, decimal literals with digits on both sides of `.`, and `max_tokens` cap (`131_072`, `VS0110`).
- **Arena AST & Bounded Parser (`crates/varta-script/src/ast.rs`, `src/parser.rs`):** Flat `AstArena` with `u32` IDs/ranges (immune to recursive `Drop` stack overflow), `max_parse_depth = 128` (`VS0113`), `max_ast_nodes = 50_000` (`VS0114`), Pratt/precedence-climbing expressions, full `VS-LANG-001` §4 EBNF (`module`, `record`, `def`, `procedure`, `let`/`var`, assignment, `return`, `raise error(...)`, `if`/`elif`/`else`, `for`, `while ... limit INTEGER`, `try`/`except IDENT as IDENT`, `break`/`continue`/`pass`, generic/non-generic calls, lists, `{k: v}` record values, postfix `.field` and `[idx]`), and `max_errors = 32` diagnostic cap (`VS0199`).
- **Fuzz & Benchmark:** `fuzz/fuzz_targets/vscript_parser.rs` (registered in `fuzz/Cargo.toml`) and `crates/varta-script/examples/ep03_a_parser_bench.rs`.
- **PRD V6/V7 Reconciliation:** Documented forward-compatibility boundary with proposed PRD V7 `VartaCache`/`VartaRESP` (`NOT AUTHORIZED`) in `docs/plan/VartaDB_PRD_V6.md` and `docs/p3/EP03_VARTASCRIPT_IMPLEMENTATION_PLAN.md`.

---

## 2. Verification & Benchmark Results

| Check | Command | Result | Notes |
|---|---|---|---|
| Formatting | `cargo fmt --all -- --check` | `PASS` | Clean |
| Crate Clippy | `cargo clippy -p varta-script --all-targets --all-features -- -D warnings` | `PASS` | Clean (0 errors) |
| Workspace Clippy (`--lib --tests`) | `cargo clippy --workspace --lib --tests --all-features -- -D warnings` | `PASS` | All workspace library & test targets clean |
| Workspace Clippy (`--all-targets`) | `cargo clippy --workspace --all-targets --all-features -- -D warnings` | `FAIL` (pre-existing) | Fails only in pre-existing `crates/varta-core/examples/td02_rule_soak.rs` (3 `clippy::manual_is_multiple_of` warnings under Rust `1.100.1`) |
| Workspace Tests (`--all-features`) | `cargo test --workspace --all-features` (`CARGO_PROFILE_DEV_DEBUG=0`) | `PASS` | Full workspace pass including `varta-script` (`conformance`: 8/8 `VST-L01..L06`/`VST-S07`; `proptest_parser`: 2/2, 1024 cases each) |
| Workspace Tests (`--no-default-features`) | `cargo test --workspace --no-default-features` (`CARGO_PROFILE_DEV_DEBUG=0`) | `PASS` | Full workspace pass |
| Fuzz Targets Compile | `cargo check --manifest-path fuzz/Cargo.toml --bins` | `PASS` | All 11 fuzz targets including `vscript_parser` compile; live 900s `cargo-fuzz` run `NOT RUN` locally |
| Governance CI | `python3 scripts/validate_governance.py --ci` | `PASS` | `#![forbid(unsafe_code)]` and acyclic workspace DAG verified |
| Parser Benchmark (`--release`) | `cargo run --release -p varta-script --example ep03_a_parser_bench` | `PASS` | `small_~512B` (402 B, 5000 iters): p50 `12.29 us`, p95 `20.58 us`, p99 `26.67 us`, `27.09 MiB/s`; `medium_~16KiB` (16,280 B, 1000 iters): p50 `269.25 us`, p95 `310.79 us`, p99 `333.58 us`, `53.20 MiB/s`; `large_~250KiB` (255,969 B, 100 iters): p50 `4959.46 us`, p95 `5681.42 us`, p99 `5973.92 us`, `45.51 MiB/s` |

---

## 3. Gate Readiness (`VARTASCRIPT_EP03_A_QUALIFICATION_GATE`)

- All `EP03-A` functional, conformance (`VST-L01..L06`, `VST-S07`), property-based (`proptest`), fuzz-compile (`vscript_parser`), benchmark, formatting, workspace test (`--all-features` and `--no-default-features`), and governance (`validate_governance.py --ci`) checks **PASS**.
- **Open items:** (1) Pre-existing `clippy::manual_is_multiple_of` in `crates/varta-core/examples/td02_rule_soak.rs` (untouched outside `EP03-A` scope); (2) 900s live `cargo-fuzz` execution (`NOT RUN` locally, requires nightly Linux/CI runner).
- **Recommendation:** Ready for **`VARTASCRIPT_EP03_A_QUALIFICATION_GATE`** review and owner authorization before starting `EP03-B`.
