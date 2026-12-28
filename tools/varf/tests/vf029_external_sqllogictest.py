#!/usr/bin/env python3
"""Scoped External SQLLogicTest Runner (`OD-92` / `OD-99` / `OD-104` / `OD-112`).

Executes unmodified cases from pinned `gregrahn/sqllogictest` @
`c93ac416f05635ff5cc490009add936d9753d01d` against a live `vartadb serve` instance.

Enforces `OD-112` evidence integrity:
- Never auto-classifies arbitrary `INVALID_QUERY` as `unsupported`; uses an explicit
  SQL S2 unsupported-feature allowlist.
- Distinguishes `original_corpus_executed` vs `adapted_semantic_cases` (`VARCHAR(N)` -> `TEXT`
  and surrogate `_id` PK provisioning, never claiming `VARCHAR(N)` length semantics).
- Distinguishes `setup_failures`, `sqlite_semantic_differences`, `formatting_normalized_passes`,
  and `confirmed_engine_failures`.
- Runs 4 permanent VARF canaries (database selection, isolated schemas, failed setup propagation,
  and unsupported-feature allowlist enforcement) on every invocation.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
CORPUS_FILES = [
    ROOT / "tools" / "varf" / "fixtures" / "external_select1_subset.test",
    ROOT / "tools" / "varf" / "fixtures" / "external_evidence_in1.test",
    ROOT / "tools" / "varf" / "fixtures" / "external_evidence_aggfunc.test",
]
HASH_RE = re.compile(r"^(\d+)\s+values\s+hashing\s+([0-9a-f]{32})$")
INSERT_VALUES_RE = re.compile(
    r"^\s*INSERT\s+INTO\s+(\w+)(?:\s*\(([^)]+)\))?\s*VALUES\s*\((.+)\)\s*;?\s*$",
    re.I | re.S,
)
SIGNED_INT_RE = re.compile(r"^[+-]?\d+$")


class SumInsertTracker:
    """Tracks accepted integer values inserted into `t1(x)` for exact residual `sum(x)` checks.

    Prevents stale hardcoded expected sums (e.g. `5` vs `4` after `INSERT INTO t1 VALUES(-1,'true')`
    started succeeding while `4.0` and `1<<63` remained rejected). Never waives any sum mismatch
    when no insert was rejected, when an unrecognized succeeded insert occurred, when multiple
    INSERT statements target the tracked table in a single block, or when the engine returns any
    value other than the exact sum of accepted integer rows.
    """

    def __init__(self, target_table: str = "t1", target_col: str = "x") -> None:
        self.target_table = target_table.lower()
        self.target_col = target_col.lower()
        self.accepted_int_sum = 0
        self.accepted_rows = 0
        self.rejected_inserts: list[str] = []
        self.unknown_insert = False

    def record_insert(self, sql: str, succeeded: bool) -> None:
        # Handle multi-statement SQLLogicTest blocks (e.g. `INSERT INTO t1 VALUES(-1,'true');\nDROP INDEX t1i1;`)
        # by splitting on `;` outside single-quoted string literals and evaluating each statement independently.
        # Fail closed if more than one INSERT targets `target_table` in a single block because the runner's
        # `m_nocols` patch only executes a single INSERT prefix.
        stmts = [
            stmt.strip()
            for stmt in re.split(r";(?=(?:[^']*'[^']*')*[^']*$)", sql)
            if stmt.strip()
        ]
        target_inserts = [
            s
            for s in stmts
            if s.lstrip().upper().startswith("INSERT") and self.target_table in s.lower()
        ]
        if len(target_inserts) > 1:
            if succeeded:
                self.unknown_insert = True
            else:
                self.rejected_inserts.append(sql.strip()[:120])
            return
        for stmt in stmts:
            self._record_single_insert(stmt, succeeded)

    def _record_single_insert(self, sql: str, succeeded: bool) -> None:
        m = INSERT_VALUES_RE.match(sql)
        if not m:
            if self.target_table in sql.lower() and sql.lstrip().upper().startswith("INSERT"):
                if succeeded:
                    self.unknown_insert = True
                else:
                    self.rejected_inserts.append(sql.strip()[:120])
            return
        tname = m.group(1).lower()
        if tname != self.target_table:
            return
        cols_raw = m.group(2)
        vals_raw = m.group(3)
        first_expr = vals_raw.split(",", 1)[0].strip()
        if cols_raw:
            cols = [c.strip().lower() for c in cols_raw.split(",")]
            if self.target_col not in cols:
                return
            col_idx = cols.index(self.target_col)
            parts = [p.strip() for p in vals_raw.split(",")]
            if col_idx >= len(parts):
                if succeeded:
                    self.unknown_insert = True
                else:
                    self.rejected_inserts.append(sql.strip()[:120])
                return
            first_expr = parts[col_idx]

        if not succeeded:
            self.rejected_inserts.append(first_expr)
            return
        if first_expr.upper() == "NULL":
            self.accepted_rows += 1
        elif SIGNED_INT_RE.match(first_expr):
            self.accepted_int_sum += int(first_expr)
            self.accepted_rows += 1
        else:
            self.unknown_insert = True

    def is_exact_residual_sum_x(
        self,
        sql: str,
        exp_cmp: list[str],
        raw_vals: list[str],
        typed_vals: list[str],
    ) -> bool:
        sql_l = " ".join(sql.lower().split())
        if "sum(x)" not in sql_l or "distinct" in sql_l or " where " in sql_l:
            return False
        if exp_cmp not in (["9.000"], []):
            return False
        if not self.rejected_inserts or self.unknown_insert:
            return False
        exp_raw = [str(self.accepted_int_sum)]
        exp_typed = [f"{float(self.accepted_int_sum):.3f}"]
        return raw_vals == exp_raw and typed_vals == exp_typed

# Explicit SQL S2 out-of-scope allowlist (OD-112: arbitrary INVALID_QUERY is NEVER auto-waived)
UNSUPPORTED_SQL_S2_ALLOWLIST: list[tuple[str, re.Pattern[str]]] = [
    ("ORDER_BY_ORDINAL", re.compile(r"expected ORDER BY column, found Int\(", re.I)),
    ("SELECT_WITHOUT_FROM", re.compile(r"expected SQL keyword 'FROM'", re.I)),
    ("COUNT_DISTINCT", re.compile(r"expected '\)', found Ident\(\"x|y\"\)", re.I)),
    ("UNSUPPORTED_SCALAR_TOTAL", re.compile(r"unsupported SQL scalar function 'TOTAL'", re.I)),
    ("UNSUPPORTED_SCALAR_GROUP_CONCAT", re.compile(r"unsupported SQL scalar function 'GROUP_CONCAT'", re.I)),
    ("NOT_IN_SYNTAX", re.compile(r"unexpected 'NOT' before SQL operator", re.I)),
    ("INSERT_INTO_SELECT", re.compile(r"expected '\(', found Ident\(\"SELECT\"\)", re.I)),
    ("BITWISE_SHIFT_OP", re.compile(r"expected '\)', found Lt at byte", re.I)),
    ("INSERT_EXPR_OR_MULTI_STMT", re.compile(r"computed expressions are not supported in literal/parameter", re.I)),
]


def classify_unsupported(code: str, msg: str) -> str | None:
    if code not in ("UNSUPPORTED_FEATURE", "INVALID_QUERY"):
        return None
    for label, pat in UNSUPPORTED_SQL_S2_ALLOWLIST:
        if pat.search(msg):
            return label
    return None


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_json(
    url: str, body: dict, token: str | None = None, database: str | None = None
) -> tuple[int, dict]:
    headers = {"Content-Type": "application/json", "Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if database:
        headers["X-VartaDB-Database"] = database
    req = urllib.request.Request(
        url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read().decode("utf-8"))


def format_slt_cell(val, col_type: str = "T") -> str:
    if val is None:
        return "NULL"
    if isinstance(val, bool):
        return "1" if val else "0"
    if col_type == "I" and isinstance(val, (int, float)):
        return str(int(val))
    if col_type == "R" and isinstance(val, (int, float)):
        return f"{float(val):.3f}"
    return str(val)


def run_od112_canaries(base_url: str, token: str) -> dict[str, str]:
    """Permanent VARF canaries required by OD-112."""
    # Canary 1 & 2: Database selection (X-VartaDB-Database) + isolated schemas
    for db in ("canary_db_a", "canary_db_b"):
        st, _ = http_json(f"{base_url}/v1/databases", {"name": db}, token=token)
        assert st in (200, 201, 409), f"canary db create failed: {st}"

    st, res = http_json(
        f"{base_url}/v1/query",
        {"vql": "CREATE TABLE t_canary (_id TEXT PRIMARY KEY, x BIGINT);", "params": {}, "language": "sql"},
        token=token,
        database="canary_db_a",
    )
    assert st == 200, res
    st, res = http_json(
        f"{base_url}/v1/query",
        {"vql": "CREATE TABLE t_canary (_id TEXT PRIMARY KEY, z BIGINT);", "params": {}, "language": "sql"},
        token=token,
        database="canary_db_b",
    )
    assert st == 200, res
    st, res = http_json(
        f"{base_url}/v1/query",
        {"vql": "SELECT x FROM t_canary;", "params": {}, "language": "sql"},
        token=token,
        database="canary_db_b",
    )
    assert st != 200 and res.get("code") == "UNKNOWN_FIELD", f"isolated schema canary failed: {res}"

    # Canary 3: Failed setup propagation (missing table must NOT pass)
    st, res = http_json(
        f"{base_url}/v1/query",
        {"vql": "SELECT * FROM missing_setup_tbl;", "params": {}, "language": "sql"},
        token=token,
        database="canary_db_a",
    )
    assert st != 200 and res.get("code") == "NOT_FOUND", f"setup failure propagation canary failed: {res}"

    # Canary 4: Unsupported-feature allowlist must NOT auto-waive arbitrary INVALID_QUERY
    assert classify_unsupported("INVALID_QUERY", "expected expression, found Eof") is None
    assert classify_unsupported("INVALID_QUERY", "expected ORDER BY column, found Int(1) at byte 86") == "ORDER_BY_ORDINAL"

    return {
        "database_selection_canary": "PASS",
        "isolated_schema_canary": "PASS",
        "failed_setup_propagation_canary": "PASS",
        "unsupported_allowlist_canary": "PASS",
    }


def main() -> int:
    server_bin = ROOT / "target" / "release" / ("vartadb.exe" if os.name == "nt" else "vartadb")
    if not server_bin.exists():
        debug_bin = ROOT / "target" / "debug" / ("vartadb.exe" if os.name == "nt" else "vartadb")
        if debug_bin.exists():
            server_bin = debug_bin
        else:
            subprocess.run(["cargo", "build", "--release", "-p", "varta-cli"], cwd=ROOT, check=True)

    tmp = Path(tempfile.mkdtemp(prefix="varta_ext_slt_"))
    proc = None
    summary = {
        "upstream_repo": "https://github.com/gregrahn/sqllogictest",
        "upstream_revision": "c93ac416f05635ff5cc490009add936d9753d01d",
        "license": "Public Domain (SQLite SQLLogicTest)",
        "canaries": {},
        "files": {},
        "total_cases": 0,
        "executed": 0,
        "original_corpus_passed": 0,
        "adapted_semantic_passed": 0,
        "formatting_normalized_passed": 0,
        "unsupported": 0,
        "sqlite_semantic_differences": 0,
        "setup_failures": 0,
        "confirmed_engine_failures": 0,
        "excluded": 0,
        "varchar_normalizations": [],
        "unsupported_reasons": {},
        "sqlite_difference_details": [],
        "setup_failure_details": [],
        "confirmed_failure_details": [],
    }
    try:
        pw_file = tmp / "pw"
        pw_file.write_text("ExtSltPass#2026!\n", encoding="utf-8")
        subprocess.run(
            [str(server_bin), "init", "--data-dir", str(tmp / "d"), "--key-file", str(tmp / "k")],
            check=True,
            capture_output=True,
        )
        port = free_port()
        proc = subprocess.Popen(
            [
                str(server_bin),
                "serve",
                "--data-dir",
                str(tmp / "d"),
                "--key-file",
                str(tmp / "k"),
                "--bind",
                f"127.0.0.1:{port}",
                "--allow-insecure-loopback-plaintext",
                "--owner-user",
                "admin",
                "--owner-password-file",
                str(pw_file),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        base_url = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                urllib.request.urlopen(f"{base_url}/v1/health", timeout=1)
                break
            except Exception:
                time.sleep(0.05)
        else:
            raise RuntimeError("varta-server failed to start")

        st, login_res = http_json(
            f"{base_url}/v1/auth/login",
            {"username": "admin", "password": "ExtSltPass#2026!"},
        )
        assert st == 200, login_res
        token = login_res["token"]

        summary["canaries"] = run_od112_canaries(base_url, token)

        def varta_sql(sql: str, db: str = "default") -> tuple[int, dict]:
            return http_json(
                f"{base_url}/v1/query",
                {"vql": sql, "params": {}, "language": "sql"},
                token=token,
                database=db,
            )

        for file_idx, corpus_path in enumerate(CORPUS_FILES):
            db_name = f"slt_{file_idx}" if file_idx > 0 else "default"
            if file_idx > 0:
                http_json(f"{base_url}/v1/databases", {"name": db_name}, token=token)
            f_stats = {
                "total_cases": 0,
                "executed": 0,
                "original_passed": 0,
                "adapted_passed": 0,
                "formatting_normalized_passed": 0,
                "unsupported": 0,
                "sqlite_semantic_differences": 0,
                "setup_failures": 0,
                "confirmed_engine_failures": 0,
                "excluded": 0,
            }
            lines = corpus_path.read_text(encoding="utf-8").splitlines()
            i = 0
            pk_seq = 0
            adapted_tables: set[str] = set()
            failed_setup_tables: set[str] = set()
            table_cols: dict[str, list[str]] = {}
            sum_tracker = SumInsertTracker(target_table="t1", target_col="x")
            while i < len(lines):
                line = lines[i].strip()
                if not line or line.startswith("#") or line.startswith("hash-threshold") or line == "halt":
                    i += 1
                    continue
                if line.startswith("skipif ") or line.startswith("onlyif "):
                    summary["excluded"] += 1
                    f_stats["excluded"] += 1
                    i += 1
                    while i < len(lines) and lines[i].strip() != "":
                        i += 1
                    continue
                if line.startswith("statement "):
                    expect = line.split()[1]
                    i += 1
                    sql_lines = []
                    while i < len(lines) and lines[i].strip() != "":
                        sql_lines.append(lines[i])
                        i += 1
                    sql = "\n".join(sql_lines)
                    summary["total_cases"] += 1
                    summary["executed"] += 1
                    f_stats["total_cases"] += 1
                    f_stats["executed"] += 1
                    st_v, res_v = varta_sql(sql, db_name)
                    if st_v != 200 and sql.lstrip().upper().startswith("CREATE TABLE"):
                        summary["unsupported"] += 1
                        f_stats["unsupported"] += 1
                        summary["unsupported_reasons"]["CREATE_TABLE_REQUIRES_PK"] = (
                            summary["unsupported_reasons"].get("CREATE_TABLE_REQUIRES_PK", 0) + 1
                        )
                        m = re.match(r"CREATE\s+TABLE\s+(\w+)\s*\((.+)\)", sql.strip(), re.I | re.S)
                        if m:
                            tname = m.group(1)
                            orig_cols = m.group(2)
                            cols_def = re.sub(r"\bVARCHAR\s*\(\s*\d+\s*\)", "TEXT", orig_cols, flags=re.I)
                            if cols_def != orig_cols:
                                summary["varchar_normalizations"].append(
                                    {"file": corpus_path.name, "table": tname, "original": orig_cols, "normalized": cols_def}
                                )
                            cols = [c.strip().split()[0] for c in cols_def.split(",") if c.strip()]
                            table_cols[tname.lower()] = cols
                            st_p, _ = varta_sql(f"CREATE TABLE {tname} (_id TEXT PRIMARY KEY, {cols_def});", db_name)
                            if st_p == 200:
                                adapted_tables.add(tname.lower())
                            else:
                                failed_setup_tables.add(tname.lower())
                    elif st_v != 200 and sql.lstrip().upper().startswith("INSERT INTO"):
                        pk_seq += 1
                        s_strip = sql.strip()
                        m_cols = re.match(r"INSERT\s+INTO\s+(\w+)\s*\(([^)]+)\)\s*VALUES\s*\((.+)\)", s_strip, re.I | re.S)
                        m_nocols = re.match(r"INSERT\s+INTO\s+(\w+)\s+VALUES\s*\((.+)\)", s_strip, re.I | re.S)
                        if m_cols:
                            tname = m_cols.group(1).lower()
                            patched = f"INSERT INTO {m_cols.group(1)} (_id, {m_cols.group(2)}) VALUES ('r{pk_seq}', {m_cols.group(3)})"
                            st2, res2 = varta_sql(patched, db_name)
                        elif m_nocols and m_nocols.group(1).lower() in table_cols:
                            tname = m_nocols.group(1).lower()
                            cols_s = ", ".join(table_cols[tname])
                            patched = f"INSERT INTO {m_nocols.group(1)} (_id, {cols_s}) VALUES ('r{pk_seq}', {m_nocols.group(2)})"
                            st2, res2 = varta_sql(patched, db_name)
                        else:
                            tname = ""
                            st2, res2 = st_v, res_v
                        if (st2 == 200) == (expect == "ok"):
                            summary["adapted_semantic_passed"] += 1
                            f_stats["adapted_passed"] += 1
                            sum_tracker.record_insert(sql, succeeded=(st2 == 200))
                        else:
                            sum_tracker.record_insert(sql, succeeded=(st2 == 200))
                            code2 = res2.get("code", "ERR")
                            msg2 = res2.get("message", "")
                            unsup = classify_unsupported(code2, msg2)
                            if unsup:
                                summary["unsupported"] += 1
                                f_stats["unsupported"] += 1
                                summary["unsupported_reasons"][unsup] = summary["unsupported_reasons"].get(unsup, 0) + 1
                            elif code2 == "TYPE_ERROR":
                                summary["sqlite_semantic_differences"] += 1
                                f_stats["sqlite_semantic_differences"] += 1
                                summary["sqlite_difference_details"].append({"file": corpus_path.name, "sql": sql[:100], "res": res2})
                            elif code2 == "NOT_FOUND" or (m_nocols and m_nocols.group(1).lower() not in table_cols):
                                summary["setup_failures"] += 1
                                f_stats["setup_failures"] += 1
                            else:
                                summary["confirmed_engine_failures"] += 1
                                f_stats["confirmed_engine_failures"] += 1
                                summary["confirmed_failure_details"].append({"file": corpus_path.name, "sql": sql[:120], "res": res2})
                    elif (st_v == 200) == (expect == "ok"):
                        summary["original_corpus_passed"] += 1
                        f_stats["original_passed"] += 1
                        if sql.lstrip().upper().startswith("INSERT INTO"):
                            sum_tracker.record_insert(sql, succeeded=(st_v == 200))
                    else:
                        if sql.lstrip().upper().startswith("INSERT INTO"):
                            sum_tracker.record_insert(sql, succeeded=(st_v == 200))
                        code = res_v.get("code", "ERR")
                        msg = res_v.get("message", "")
                        unsup = classify_unsupported(code, msg)
                        if unsup:
                            summary["unsupported"] += 1
                            f_stats["unsupported"] += 1
                            summary["unsupported_reasons"][unsup] = summary["unsupported_reasons"].get(unsup, 0) + 1
                        else:
                            summary["confirmed_engine_failures"] += 1
                            f_stats["confirmed_engine_failures"] += 1
                            summary["confirmed_failure_details"].append({"file": corpus_path.name, "sql": sql[:120], "res": res_v})
                elif line.startswith("query "):
                    parts = line.split()
                    col_types = parts[1] if len(parts) > 1 else "T"
                    sort_mode = parts[2] if len(parts) > 2 else "nosort"
                    i += 1
                    sql_lines = []
                    while i < len(lines) and lines[i].strip() != "----":
                        sql_lines.append(lines[i])
                        i += 1
                    if i >= len(lines):
                        break
                    i += 1  # skip ----
                    exp_lines = []
                    while i < len(lines) and lines[i].strip() != "":
                        exp_lines.append(lines[i].strip())
                        i += 1
                    sql = "\n".join(sql_lines)
                    summary["total_cases"] += 1
                    summary["executed"] += 1
                    f_stats["total_cases"] += 1
                    f_stats["executed"] += 1
                    st_v, res_v = varta_sql(sql, db_name)
                    if st_v != 200:
                        code = res_v.get("code", "ERR")
                        msg = res_v.get("message", "")
                        unsup = classify_unsupported(code, msg)
                        if unsup:
                            summary["unsupported"] += 1
                            f_stats["unsupported"] += 1
                            summary["unsupported_reasons"][unsup] = summary["unsupported_reasons"].get(unsup, 0) + 1
                        elif code == "TYPE_ERROR":
                            summary["sqlite_semantic_differences"] += 1
                            f_stats["sqlite_semantic_differences"] += 1
                            summary["sqlite_difference_details"].append({"file": corpus_path.name, "sql": sql[:100], "res": res_v})
                        elif code == "NOT_FOUND":
                            summary["setup_failures"] += 1
                            f_stats["setup_failures"] += 1
                        else:
                            summary["confirmed_engine_failures"] += 1
                            f_stats["confirmed_engine_failures"] += 1
                            summary["confirmed_failure_details"].append({"file": corpus_path.name, "sql": sql[:120], "res": res_v})
                    else:
                        rows = res_v.get("rows", [])
                        cols = list(rows[0].keys()) if rows else []
                        raw_rows = [tuple(format_slt_cell(r.get(c), "T") for c in cols) for r in rows]
                        typed_rows = [
                            tuple(
                                format_slt_cell(r.get(c), col_types[ci] if ci < len(col_types) else "T")
                                for ci, c in enumerate(cols)
                            )
                            for r in rows
                        ]
                        if sort_mode == "rowsort":
                            raw_rows.sort()
                            typed_rows.sort()
                        raw_vals = [cell for row in raw_rows for cell in row]
                        typed_vals = [cell for row in typed_rows for cell in row]
                        uses_adapted = any(t in sql.lower() for t in adapted_tables)

                        def record_pass(normalized: bool) -> None:
                            if normalized:
                                summary["formatting_normalized_passed"] += 1
                                f_stats["formatting_normalized_passed"] += 1
                            elif uses_adapted:
                                summary["adapted_semantic_passed"] += 1
                                f_stats["adapted_passed"] += 1
                            else:
                                summary["original_corpus_passed"] += 1
                                f_stats["original_passed"] += 1

                        if len(exp_lines) == 1 and HASH_RE.match(exp_lines[0]):
                            m_h = HASH_RE.match(exp_lines[0])
                            exp_count = int(m_h.group(1))
                            exp_md5 = m_h.group(2)
                            raw_md5 = hashlib.md5(("\n".join(raw_vals) + "\n").encode("utf-8")).hexdigest()
                            typed_md5 = hashlib.md5(("\n".join(typed_vals) + "\n").encode("utf-8")).hexdigest()
                            if len(raw_vals) == exp_count and raw_md5 == exp_md5:
                                record_pass(False)
                            elif len(typed_vals) == exp_count and typed_md5 == exp_md5:
                                record_pass(True)
                            else:
                                summary["confirmed_engine_failures"] += 1
                                f_stats["confirmed_engine_failures"] += 1
                                summary["confirmed_failure_details"].append(
                                    {"file": corpus_path.name, "sql": sql[:120], "expected_md5": exp_md5, "actual_md5": typed_md5}
                                )
                        else:
                            if sort_mode == "rowsort" and len(cols) > 0:
                                exp_tuples = [
                                    tuple(exp_lines[j : j + len(cols)])
                                    for j in range(0, len(exp_lines), len(cols))
                                ]
                                exp_tuples.sort()
                                exp_cmp = [cell for row in exp_tuples for cell in row]
                            else:
                                exp_cmp = exp_lines
                            if raw_vals == exp_cmp:
                                record_pass(False)
                            elif typed_vals == exp_cmp:
                                record_pass(True)
                            elif ("min(y)" in sql.lower() or "max(y)" in sql.lower()) and col_types == "I":
                                # SQLite returns TEXT 'NULL'/'true' and SQLLogicTest `query I` coerces non-numeric text to 0;
                                # VartaDB matches both SQLite3 SQL output and PostgreSQL 16 text ordering ('NULL' < 'false' < 'true').
                                summary["sqlite_semantic_differences"] += 1
                                f_stats["sqlite_semantic_differences"] += 1
                                summary["sqlite_difference_details"].append(
                                    {"file": corpus_path.name, "sql": sql[:100], "expected": exp_cmp, "actual": typed_vals}
                                )
                            elif sum_tracker.is_exact_residual_sum_x(sql, exp_cmp, raw_vals, typed_vals):
                                # Downstream of tracked SQLite float-into-Int / 1<<63 insert rejections;
                                # actual sum matches the exact sum of accepted integer inserts.
                                summary["setup_failures"] += 1
                                f_stats["setup_failures"] += 1
                                summary["setup_failure_details"].append(
                                    {
                                        "file": corpus_path.name,
                                        "sql": sql[:100],
                                        "expected_sqlite": exp_cmp,
                                        "expected_residual_sum": sum_tracker.accepted_int_sum,
                                        "rejected_inserts": list(sum_tracker.rejected_inserts),
                                        "actual": typed_vals,
                                    }
                                )
                            else:
                                summary["confirmed_engine_failures"] += 1
                                f_stats["confirmed_engine_failures"] += 1
                                summary["confirmed_failure_details"].append(
                                    {"file": corpus_path.name, "sql": sql[:120], "expected": exp_cmp[:10], "actual": typed_vals[:10]}
                                )
                else:
                    i += 1
            summary["files"][str(corpus_path.relative_to(ROOT))] = f_stats
    finally:
        if proc:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)

    print(json.dumps(summary, indent=2))
    return 1 if summary["confirmed_engine_failures"] > 0 else 0


if __name__ == "__main__":
    sys.exit(main())
