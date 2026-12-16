# EP03-A Qualification Report — VartaScript Bounded Lexer & Parser (`varta-script`)

- **Branch:** `p3/ep03-a-parser` (forked from `p3/ep03-vartascript-spec` at `8839f41`)
- **Crate:** `crates/varta-script` (`0.2.0-dev`, `#![forbid(unsafe_code)]`)
- **Scope:** `EP03-A` (`VS01`, `VST-L01..L06`, `VST-S07` parser bounds, `vscript_parser` fuzz target, 7×3 parser benchmark, PRD V6/V7 boundary reconciliation). `EP03-B..E` and `VartaCache`/`VartaRESP` are **NOT** implemented and remain **NOT AUTHORIZED**.
- **Syntactic-Only Boundary:** `crates/varta-script` performs UTF-8/CRLF source loading, lexing, and syntactic AST construction only. Semantic analysis, type checking, effect inference, PIR lowering, and query/VM execution (`EP03-B..E`) are not implemented.

---

## 1. Grammar Production Coverage Matrix (`VS-LANG-001` §3–4 & `ADR-0022`)

| Production / Requirement | Implementation | Conformance & Property Coverage | Status |
|---|---|---|---|
| `file = "module" qualified NL { declaration } EOF` | `Parser::parse_file`, `Parser::parse_qualified` | `VST-L01`, `VST-L04`, `VST-L05`, `proptest_parser` | `VERIFIED` |
| `record_decl`, `field` | `Parser::parse_record_decl` (non-empty fields, reserved name guard `VS0112`) | `VST-L04` (`G05`), `VST-L05` | `VERIFIED` |
| `function_decl` (`def ... [read]`) & `procedure_decl` (`read \| write` required) | `Parser::parse_function_decl`, `Parser::parse_procedure_decl` | `VST-L04` (`G01`–`G06`), `VST-L05` | `VERIFIED` |
| `params`, `param`, `type` (`IDENT [ "[" type { "," type } "]" ]`) | `Parser::parse_param_list`, `Parser::parse_type` (depth-guarded) | `VST-L04`, `VST-L05` | `VERIFIED` |
| `suite = NL INDENT stmt { stmt } DEDENT` | `Parser::parse_suite`, `Lexer::handle_line_start` (4-space, `VS0104`/`VS0105`) | `VST-L02`, `VST-L04`, `VST-L05` | `VERIFIED` |
| `local`, `assignment`, `return_stmt`, `break`/`continue`/`pass` | `Parser::parse_local_stmt`, `parse_assign_stmt`, `parse_return_stmt` | `VST-L04`, `VST-L05` | `VERIFIED` |
| `raise_stmt = "raise" "error" "(" STRING "," STRING ")"` | `Parser::parse_raise_stmt` (double-quoted literal required, `VS0115`) | `VST-L04` (`G04`/`G06`), `VST-L05` | `VERIFIED` |
| `if_stmt`, `for_stmt`, `while_stmt` (`limit INTEGER`), `try_stmt` (`except IDENT as IDENT`) | `Parser::parse_if_stmt`, `parse_for_stmt`, `parse_while_stmt` (`VS0115`), `parse_try_stmt` | `VST-L04` (`G02`/`G04`/`G06`), `VST-L05` | `VERIFIED` |
| Expressions (`or`, `and`, `not`, non-chained `comparison`, `+`/`-`, `*`/`/`/`%`, unary `-`, postfix `.IDENT`/`[expr]`) | Precedence-climbing in `Parser::parse_or_expr`..`parse_postfix` (`VS0116` on chained comparisons) | `VST-L04`, `VST-L05`, `proptest_parser` | `VERIFIED` |
| `primary`, `literal`, `call` (`qualified ["[" type "]"] "(" [args] ")"`), `list`, `record_value` | `Parser::parse_primary`, `looks_like_call` lookahead disambiguation (`a.b[0]` vs `a.b[T](x)`) | `VST-L04` (`vst_l04_call_vs_index_disambiguation`) | `VERIFIED` |
| Lexical rules (UTF-8, CRLF->LF, `()`/`[]` continuation, `#` comments, escapes `\u{hex}`, `"""..."""`, `_` int, `.` decimal) | `SourceFile::from_bytes`, `Lexer` (`VS0101`–`VS0110`) | `VST-L01`, `VST-L02`, `VST-L03`, `proptest_parser` | `VERIFIED` |
| Resource bounds & arena `Drop` safety (`256 KiB`, `131_072` tokens, `128` depth, `50k` AST nodes, `<= 32` diagnostics) | `CompilerLimits`, `AstArena` flat `Vec`s, `DiagnosticBag` (`VS0101`/`VS0110`/`VS0113`/`VS0114`/`VS0199`) | `VST-L06`, `VST-S07`, `proptest_parser`, `ep03_a_parser_bench` profile 7 | `VERIFIED` |

---

## 2. Controlled Parser Benchmark Matrix (`B04` — 7 Profiles × 3 Repetitions)

- **Raw Log:** [docs/benchmarks/ep03_a_parser_bench.log](../benchmarks/ep03_a_parser_bench.log)
- **Hardware / Toolchain:** Apple M1 (`arm64`, 8 GiB RAM), macOS Darwin `24.5.0`, `rustc 1.100.1` (`2026-11-25`), `--release`
- **Process Memory (`/usr/bin/time -l`):** Maximum RSS `66,879,488` bytes (~63.8 MiB), Peak Memory Footprint `16,254,336` bytes (~15.5 MiB)
- **Historical `da94c00` Baseline (preserved):** `small_~512B` `27.09 MiB/s` (`p50=12.29 us`), `medium_~16KiB` `53.20 MiB/s` (`p50=269.25 us`), `large_~250KiB` `45.51 MiB/s` (`p50=4959.46 us`)

| Profile | Bytes | Tokens | AST Nodes | Alloc Bytes | Rep 1–3 `lex_p50` (us) | Rep 1–3 `parse_p50` (us) | Rep 1–3 `total_p50` (us) | Rep 1–3 `total_p99` (us) | Rep 1–3 Throughput (MiB/s) | Outcome |
|---|---:|---:|---:|---:|---|---|---|---|---|---|
| `1_small_~512B` | 402 | 124 | 55 | 9,874 | 5.75 / 5.71 / 5.62 | 4.67 / 4.71 / 4.62 | 12.17 / 12.21 / 12.08 | 19.54 / 12.96 / 19.12 | 29.36 / 31.18 / 31.30 | `ok=true` |
| `2_1KiB` | 906 | 280 | 127 | 22,474 | 12.58 / 12.67 / 12.54 | 10.33 / 10.58 / 10.50 | 26.46 / 26.83 / 26.58 | 34.21 / 30.04 / 33.83 | 32.11 / 31.58 / 32.08 | `ok=true` |
| `3_16KiB` | 16,280 | 5,012 | 2,311 | 404,760 | 242.04 / 246.58 / 253.38 | 159.38 / 165.96 / 166.38 | 459.33 / 497.00 / 505.67 | 541.21 / 780.25 / 743.67 | 33.54 / 30.74 / 29.70 | `ok=true` |
| `4_128KiB` | 131,026 | 40,112 | 18,511 | 3,241,106 | 2332.75 / 2259.83 / 2240.38 | 1397.46 / 1327.00 / 1340.54 | 4226.92 / 4153.00 / 4153.17 | 13790.67 / 5500.17 / 6906.79 | 23.48 / 29.63 / 29.67 | `ok=true` |
| `5_near_max_~255KiB` | 261,099 | 79,736 | 36,799 | 6,443,563 | 4704.33 / 4864.71 / 4660.83 | 2766.62 / 2864.29 / 2723.12 | 8619.12 / 9198.58 / 8546.42 | 13104.08 / 13579.54 / 9941.46 | 28.26 / 26.34 / 28.88 | `ok=true` |
| `6_deep_valid_100` | 258 | 224 | 10 | 11,650 | 10.46 / 10.33 / 10.58 | 11.75 / 11.62 / 11.71 | 23.21 / 23.00 / 23.29 | 24.83 / 30.58 / 24.75 | 10.56 / 10.53 / 10.52 | `ok=true` |
| `7_malformed_depth_160` | 377 | 342 | 5 | 17,113 | 16.50 / 16.58 / 16.88 | 13.83 / 13.71 / 13.79 | 31.42 / 31.42 / 31.79 | 38.25 / 40.29 / 32.71 | 11.40 / 11.30 / 11.30 | `ok=false` (`VS0113`) |

---

## 3. Verification, Hosted CI & Native Equivalence Status (`B02`, `B03`, `B05`)

| Check | Command / Runner | Result | Notes |
|---|---|---|---|
| Formatting | `cargo fmt --all -- --check` | `PASS` | Clean |
| Workspace Clippy (`--all-targets`) | `cargo clippy --workspace --all-targets --all-features -- -D warnings` | `PASS` | 0 warnings (remediated 3 `manual_is_multiple_of` warnings in `crates/varta-core/examples/td02_rule_soak.rs`) |
| Workspace Release Build | `cargo build --workspace --release` | `PASS` | Clean on `8f13078b9bc0b78f575474dc17e073f2f83550ca` (`6m 57s`) |
| Workspace Tests (`--all-features`) | `cargo test --workspace --all-features` | `PASS` | Full workspace pass including `varta-script` (`conformance`: 8/8; `proptest_parser`: 2/2 × 1,024 cases) |
| Workspace Tests (`--no-default-features`) | `cargo test --workspace --no-default-features` | `PASS` | Full workspace pass |
| Fuzz Targets Compile | `cargo check --manifest-path fuzz/Cargo.toml --bins` | `PASS` | All 11 fuzz targets including `vscript_parser` compile cleanly |
| Live 900s `vscript_parser` Fuzzing | `cargo-fuzz` (`x86_64-unknown-linux-gnu`) | `NOT RUN` | **Blocked:** pending owner approval & merge of the CI-only `qualify-fuzz.yml` PR on `main` (which adds `vscript_parser` to the hardcoded 10-target matrix) or a provisioned Linux GNU runner |
| Governance CI | `python3 scripts/validate_governance.py --ci` | `PASS` | `#![forbid(unsafe_code)]` and acyclic workspace DAG verified |
| VARF Unit Tests | `python3 -m unittest discover -s tools/varf/tests -v` | `PASS` | Verified on `p3/ep03-a-parser` |
| VARF Self-Test | `python3 tools/varf/varf.py self-test` | `PASS` | Verified on `p3/ep03-a-parser` |
| Hosted `VartaDB CI` (`49742821598`) | `Format/Clippy`, `ubuntu-latest`, `windows-latest` | `PASS` | `macos-latest` was `CANCELLED` in run `49742821598` (rerun pending/optional under native macOS equivalence below) |

### Native `aarch64-apple-darwin` Equivalence Package (for Owner Acceptance)

- **Code Commit SHA:** `8f13078b9bc0b78f575474dc17e073f2f83550ca` (`p3/ep03-a-parser`, no code changes after `8f13078`)
- **Toolchain:** `rustc 1.100.1 (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`
- **Host / OS:** `Darwin daniels-MacBook-Air.local 24.5.0 Darwin Kernel Version 24.5.0: Tue Apr 22 19:48:46 PDT 2025; root:xnu-11417.121.6~2/RELEASE_ARM64_T8103 arm64` (Apple M1)
- **`Cargo.lock` SHA-256:** `f666713b8dcf25f771288eba948990ef773dedda4e544745296461876ae5b483`
- **Verified Native Scope on `8f13078`:** `cargo build --workspace --release` (`PASS`), `cargo clippy --workspace --all-targets --all-features -- -D warnings` (`PASS`), `cargo test --workspace --all-features` (`PASS`), `cargo test --workspace --no-default-features` (`PASS`), `python3 scripts/validate_governance.py --ci` (`PASS`).

---

## 4. Gate Readiness (`VARTASCRIPT_EP03_A_QUALIFICATION_GATE`)

- All local `EP03-A` code, grammar coverage, 7×3 benchmark, workspace release build, workspace clippy (`--all-targets --all-features -D warnings`), workspace test (`--all-features` and `--no-default-features`), fuzz compile check, governance, VARF, and hosted Linux/Windows CI (`49742821598`) checks **PASS**.
- **Documented Blocker (`B02`):** 900s live `cargo-fuzz` execution for `vscript_parser` remains `NOT RUN` pending owner approval & merge of the CI-only `qualify-fuzz.yml` PR on `main` (or a provisioned Linux GNU runner).
- **Manifest:** [EP03_A_QUALIFICATION_MANIFEST.json](EP03_A_QUALIFICATION_MANIFEST.json).
