# VartaDB Unified CLI Technical Specification (`CLI01–10`)

**Version:** 1.0 (PRD V6 Companion) | **Date:** 2026-12-13 | **Status:** `DRAFT FOR OWNER REVIEW`  
**Executable:** `vartadb` (`crates/varta-cli`) | **Governing Authority:** [VartaDB_PRD_V6.md §8](VartaDB_PRD_V6.md) | **Test Domain:** `VF-028`

---

## 1. Current Baseline vs PRD V6 Target (`CLI01–10`)

**Currently Verified in `crates/varta-cli` (`VQL13`):** `init`, `serve`, `query` (`--language`, `--language-version`), `shell` (`.language`, `.version`, `.format`, `.exit`, `begin`/`commit`/`rollback`), `format` (`--source-version 0.4|0.2-legacy`), `backup`, `restore`, `inspect`, password via `--password-file` or stdin.  
**Planned under `CLI01–10`:** Meta-command standardization (`\...`), scoped connection profiles, authorized metadata navigation, table/CSV/JSON formatting, `stdout`/`stderr` machine separation, timing/`EXPLAIN`, and `VF-028` PTY/cross-platform suites.

---

## 2. Command Surface & Exit Codes (`CLI01`, `CLI02`, `CLI07`, `CLI08`)

### Subcommands
- `vartadb init --data-dir <DIR> --key-file <FILE>`
- `vartadb serve --data-dir <DIR> --key-file <FILE> [--bind <ADDR>] [--tls-cert ...] [--tls-key ...] [--backup-root-dir ...]`
- `vartadb query [--profile <NAME> | --url <URL>] [--database <DB>] --language vartaql|sql [--language-version <VER>] [--vql <STMT> | --file <PATH>] [--param k=v ...] [--output table|json|csv] [--fail-fast] [--timeout-ms <N>]`
- `vartadb shell` (Interactive REPL with parser completeness check, multiline buffer without blank-line terminator, `Ctrl+C` query cancellation, and safe language switching on one authenticated session/transaction)
- `vartadb format [--vql <STMT> | --file <PATH>] [--source-version 0.4|0.2-legacy]`
- `vartadb profile {add|list|use|remove}` *(connection metadata only; never stores plaintext passwords)*
- `vartadb admin {users|audit|databases|contracts|mutations}` *(mirrors RBAC-protected `/v1/admin/*`, `/v1/databases`, `/v1/contracts`, `/v1/mutations/*`)*
- `vartadb backup` / `vartadb restore` / `vartadb inspect`

### Deterministic Exit Codes (`CLI08`, `VF-028`)
| Exit Code | Meaning |
|---|---|
| `0` | Success |
| `1` | General CLI usage / argument / local I/O error |
| `2` | Query syntax / binding / semantic error (`INVALID_QUERY`, `TYPE_ERROR`, `UNKNOWN_FIELD`, `UNSUPPORTED_*`) |
| `3` | Authentication / authorization failure (`UNAUTHENTICATED`, `FORBIDDEN`) |
| `4` | Conflict / constraint / assertion / contract failure (`CONFLICT`, `CONSTRAINT_VIOLATION`, `ASSERTION_FAILED`, `CONTRACT_VIOLATION`) |
| `5` | Timeout / cancellation / resource limit (`DEADLINE_EXCEEDED`, `CANCELLED`, `RESOURCE_LIMIT`) |
| `6` | Transport / TLS / server unreachable |
| `7` | Durability / corruption / uncertain commit (`STORAGE_ERROR`, `CORRUPTION`, `UNKNOWN_COMMIT`) |

---

## 3. REPL Meta-Commands (`CLI03`, `CLI04`, `CLI07`)

Meta-commands are parsed by the CLI frontend **independently** of VartaQL/SQL grammar before sending statements to `/v1/query`. Transitional `.`-prefixed commands (`.language`, `.version`, `.format`, `.exit`) remain supported with deprecation warnings until removed by owner decision.

| Meta-Command | Description |
|---|---|
| `\help` | Show REPL commands and active connection/language/version/database state |
| `\language vartaql\|sql` | Switch active dialect explicitly on the current session/transaction (no implicit commit) |
| `\version <0.4\|0.2-legacy\|S1/S2\|default>` | Set negotiated `language_version` |
| `\databases` | List authorized databases via `GET /v1/databases` |
| `\use <db>` | Switch active `X-Varta-Database` header on the session |
| `\tables` | List authorized collections/tables in current database via `GET /v1/catalog` |
| `\describe <name>` | Inspect authorized schema, `Optional`/`Nullable` flags, and indexes |
| `\indexes <name>` | List indexes on `<name>` |
| `\timing [on\|off]` | Toggle per-query roundtrip/execution timing display on `stderr` |
| `\format [table\|json\|csv\|<vql>]` | Set output format or run offline `vartaql` canonical formatter |
| `\features` | Display `GET /v1/capabilities` server manifest |
| `\quit` | Logout cleanly (`POST /v1/auth/logout`) and exit |

---

## 4. Security, Output & Batch Scripting Contracts (`CLI05`, `CLI06`, `CLI09`, `CLI10`)

- **Credential Hygiene (`CLI09`):** Passwords/tokens are read ONLY from interactive TTY prompt (echo disabled), `--password-file` (must not be world-readable on Unix), `VARTA_PASSWORD_FD`, or stdin. Never accept `--password` on argv and never write secrets or literal credentials to REPL history (`~/.vartadb_history` opt-in with secret redaction).
- **TLS & Policy Parity (`CLI09`):** TLS 1.3 verification enabled by default (`--ca-cert` for custom CAs); no insecure bypass flag in default builds. All CLI queries/mutations/admin calls route through `/v1` RBAC, quotas, and guarded-mutation workflows.
- **Machine Output (`CLI05`, `CLI06`):** In `--output json|csv`, query rows go strictly to `stdout`; prompts, timing, and error diagnostics go strictly to `stderr`. Bounded streaming prevents unbounded client buffering.
- **Script Runner (`CLI08`):** Submits one complete statement per `/v1/query` request (no stacked multi-statement bypass). With `--in-txn --fail-fast`, any statement failure triggers explicit `ROLLBACK` before exiting nonzero.
- **Portability (`CLI10`, `VF-028`):** Automated PTY + noninteractive tests on Linux, macOS, and Windows verifying quoting, UTF-8/CRLF handling, disconnect/abort, and exit codes.
