# EP03-A Qualification Report — VartaScript Bounded Lexer & Parser (`varta-script`)

- **Branch:** `p3/ep03-a-parser` (reconciled with `origin/phase-3-dev` `63fa101bbf0b4fe8f913ed07ee4d92761931b8b6`)
- **Frozen Integrated Code/CI/Fuzz Candidate SHA:** `444207ce0f789df1751821f68e8e5a7b7f63cb85`
- **TD03 `phase-3-dev` Merge SHA (PR #1):** `63fa101bbf0b4fe8f913ed07ee4d92761931b8b6`
- **CI-Only `qualify-fuzz.yml` `main` Merge SHA (PR #3):** `dc2859e5cde8dcd568ea25c035599a6b7665b6d7`
- **Source Equivalence:** Doc/manifest-only update over `444207ce0f789df1751821f68e8e5a7b7f63cb85` (zero `crates/`, `Cargo.*`, or `fuzz/` edits).
- **Crate:** `crates/varta-script` (`0.2.0-dev`, `#![forbid(unsafe_code)]`)
- **Scope:** `EP03-A` (`VS01`, `VST-L01..L06`, `VST-S07` parser bounds, `vscript_parser` 900s fuzzing, 7×3 parser benchmark, PRD V6/V7 boundary reconciliation). `EP03-B..E` and `VartaCache`/`VartaRESP` are **NOT** implemented and remain **NOT AUTHORIZED**.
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

## 3. Verification, Hosted CI, Fuzzing & Native Equivalence (`444207c`)

| Check | Command / Runner | Result | Notes |
|---|---|---|---|
| Formatting | `cargo fmt --all -- --check` | `PASS` | Clean on `444207c` |
| Workspace Clippy (`--all-targets`) | `cargo clippy --workspace --all-targets --all-features -- -D warnings` | `PASS` | 0 warnings on `444207c` |
| Workspace Release Build | `cargo build --workspace --release` | `PASS` | Clean on `444207ce0f789df1751821f68e8e5a7b7f63cb85` (`2m 26s`) |
| Workspace Tests (`--all-features`) | `cargo test --workspace --all-features` | `PASS` | Full workspace pass on `444207c` (includes `varta-script` conformance/proptest, `td03_vartaundo`, `td03_ssi_gc_regressions`, `td02_vartarules`, `m14_*`, `m15_*`, `vf028_cli_integration`) |
| Workspace Tests (`--no-default-features`) | `cargo test --workspace --no-default-features` | `PASS` | Full workspace pass on `444207c` |
| Fuzz Targets Compile | `cargo check --manifest-path fuzz/Cargo.toml --bins` | `PASS` | All 11 fuzz targets including `vscript_parser` compile cleanly |
| **900s `vscript_parser` Linux GNU ASan Fuzzing** | `qualify-fuzz.yml` ([run `49800459910`](https://github.com/vartadb/VartaDB/actions/runs/49800459910)) | `PASS` | Source SHA `444207c`, `rustc 1.102.0-nightly (2c3183f9c 2026-12-15)`, `cargo-fuzz 0.13.2`, `x86_64-unknown-linux-gnu`; `901s`, `7,458,289` execs (`8,277` exec/s avg), `cov: 981`, `ft: 5226`, `corp: 1655/392Kb`, `new_units_added: 10,217`, `slowest_unit_time_sec: 0`, peak RSS `581 MB`, `0` crashes/panics/sanitizer findings |
| Governance CI | `python3 scripts/validate_governance.py --ci` | `PASS` | `#![forbid(unsafe_code)]` and acyclic workspace DAG verified |
| VARF Unit Tests | `python3 -m unittest discover -s tools/varf/tests -v` | `PASS` | 3/3 on `444207c` |
| VARF Self-Test | `python3 tools/varf/varf.py self-test` | `PASS` | Verified on `444207c` |
| VARF Smoke (`disk`, seed `42`) | `varf.py run --suite smoke --profile disk --seed 42` + `verify-manifest` | `PASS` | Manifest integrity verified on `444207c` |
| Hosted `VartaDB CI` ([run `49800467132`](https://github.com/vartadb/VartaDB/actions/runs/49800467132)) | `Format, Clippy & Dependency Checks` | `PASS` | On `444207ce0f789df1751821f68e8e5a7b7f63cb85` |
| Hosted `VartaDB CI` ([run `49800467132`](https://github.com/vartadb/VartaDB/actions/runs/49800467132)) | `Test (ubuntu-latest)` | `PASS` | On `444207ce0f789df1751821f68e8e5a7b7f63cb85` |
| Hosted `VartaDB CI` ([run `49800467132`](https://github.com/vartadb/VartaDB/actions/runs/49800467132)) | `Test (windows-latest)` | `PASS` | On `444207ce0f789df1751821f68e8e5a7b7f63cb85` |
| Hosted `VartaDB CI` ([run `49800467132`](https://github.com/vartadb/VartaDB/actions/runs/49800467132)) | `Test (macos-latest)` | `CANCELLED` | Preserved as `CANCELLED` (NOT `PASS`); covered by Owner-accepted native `aarch64-apple-darwin` equivalence on `444207c` |

### 900s `vscript_parser` Fuzz Artifact SHA-256 (`49800459910`)

- `env_vscript_parser.txt`: `4c02828a5b53bf2b2650528723f2f6f3fcd9a02ac52d879876a7537e2dc3db28`
- `vscript_parser.log`: `ee1c367d0487fd39456e805526fdd3722b9b2c548d2c41a1e0bfd13f3057395d`
- `vscript_parser_build.log`: `09acc4334e74760c32f8b166757f359a8dbd52d394ab4a06fcda168d9f39cd10`
- `vscript_parser_smoke.log`: `8a3b4539baca2be2102a358e436d71729949d242bbae0d87398ac1aac0527b8a`

### Native `aarch64-apple-darwin` Equivalence Package (`444207c`, Owner-Accepted)

- **Frozen Code Commit SHA:** `444207ce0f789df1751821f68e8e5a7b7f63cb85` (`p3/ep03-a-parser`, zero code changes after `444207c`)
- **Toolchain:** `rustc 1.100.1 (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`
- **Host / OS:** `Darwin daniels-MacBook-Air.local 24.5.0 Darwin Kernel Version 24.5.0: Tue Apr 22 19:48:46 PDT 2025; root:xnu-11417.121.6~2/RELEASE_ARM64_T8103 arm64` (Apple M1)
- **Verified Native Scope on `444207c`:** `cargo build --workspace --release` (`PASS`), `cargo clippy --workspace --all-targets --all-features -- -D warnings` (`PASS`), `cargo test --workspace --all-features` (`PASS`), `cargo test --workspace --no-default-features` (`PASS`), `cargo fmt --all -- --check` (`PASS`), `python3 scripts/validate_governance.py --ci` (`PASS`), `varf` (`PASS`).

---

## 4. Gate Status (`VARTASCRIPT_EP03_A_OWNER_ACCEPTANCE_GATE`)

- **Recommendation:** **`GO`** for **`VARTASCRIPT_EP03_A_OWNER_ACCEPTANCE_GATE`**.
- All `EP03-A` functional, grammar conformance (`VST-L01..L06`, `VST-S07`), 1,024-case `proptest`, 7×3 benchmark, 900s Linux GNU ASan `vscript_parser` fuzzing (`49800459910`), hosted Linux/Windows CI (`49800467132`), native `aarch64-apple-darwin` equivalence (`444207c`), governance, and VARF checks **PASS**.
- **Manifest:** [EP03_A_QUALIFICATION_MANIFEST.json](EP03_A_QUALIFICATION_MANIFEST.json).
