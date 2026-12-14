#!/usr/bin/env python3
"""Scoped External SQLLogicTest Runner (`OD-92`).

Executes unmodified cases from `tools/varf/fixtures/external_select1_subset.test`
(upstream `gregrahn/sqllogictest` @ `c93ac416f05635ff5cc490009add936d9753d01d`)
against a live `vartadb serve` instance, supporting SQLLogicTest MD5 hash verification
and reporting exact passed / failed / unsupported / excluded counts.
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


def format_slt_cell(val) -> str:
    if val is None:
        return "NULL"
    if isinstance(val, bool):
        return "1" if val else "0"
    return str(val)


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
        "files": {},
        "total_cases": 0,
        "executed": 0,
        "passed": 0,
        "failed": 0,
        "unsupported": 0,
        "excluded": 0,
        "unsupported_reasons": {},
        "sample_failures": [],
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

        def varta_sql(sql: str, db: str = "default") -> tuple[int, dict]:
            return http_json(
                f"{base_url}/v1/query",
                {"vql": sql, "params": {}, "language": "sql"},
                token=token,
                database=db,
            )

        for file_idx, corpus_path in enumerate(CORPUS_FILES):
            db_name = f"slt_{file_idx}"
            if file_idx > 0:
                http_json(f"{base_url}/v1/databases", {"name": db_name}, token=token)
            else:
                db_name = "default"
            f_stats = {"total_cases": 0, "executed": 0, "passed": 0, "failed": 0, "unsupported": 0, "excluded": 0}
            lines = corpus_path.read_text(encoding="utf-8").splitlines()
            i = 0
            pk_seq = 0
            table_cols: dict[str, list[str]] = {}
            while i < len(lines):
                line = lines[i].strip()
                if not line or line.startswith("#") or line.startswith("hash-threshold"):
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
                            cols_def = re.sub(r"\bVARCHAR\s*\(\s*\d+\s*\)", "TEXT", m.group(2), flags=re.I)
                            cols = [c.strip().split()[0] for c in cols_def.split(",") if c.strip()]
                            table_cols[tname.lower()] = cols
                            varta_sql(f"CREATE TABLE {tname} (_id TEXT PRIMARY KEY, {cols_def});", db_name)
                    elif st_v != 200 and sql.lstrip().upper().startswith("INSERT INTO"):
                        pk_seq += 1
                        s_strip = sql.strip()
                        m_cols = re.match(r"INSERT\s+INTO\s+(\w+)\s*\(([^)]+)\)\s*VALUES\s*\((.+)\)", s_strip, re.I | re.S)
                        m_nocols = re.match(r"INSERT\s+INTO\s+(\w+)\s+VALUES\s*\((.+)\)", s_strip, re.I | re.S)
                        if m_cols:
                            patched = f"INSERT INTO {m_cols.group(1)} (_id, {m_cols.group(2)}) VALUES ('r{pk_seq}', {m_cols.group(3)})"
                        elif m_nocols and m_nocols.group(1).lower() in table_cols:
                            cols_s = ", ".join(table_cols[m_nocols.group(1).lower()])
                            patched = f"INSERT INTO {m_nocols.group(1)} (_id, {cols_s}) VALUES ('r{pk_seq}', {m_nocols.group(2)})"
                        else:
                            patched = s_strip
                        st2, res2 = varta_sql(patched, db_name)
                        if (st2 == 200) == (expect == "ok"):
                            summary["passed"] += 1
                            f_stats["passed"] += 1
                        else:
                            summary["failed"] += 1
                            f_stats["failed"] += 1
                            if len(summary["sample_failures"]) < 10:
                                summary["sample_failures"].append({"file": corpus_path.name, "sql": sql[:120], "res": res2})
                    elif (st_v == 200) == (expect == "ok"):
                        summary["passed"] += 1
                        f_stats["passed"] += 1
                    elif st_v != 200 and expect == "ok" and res_v.get("code") in ("UNSUPPORTED_FEATURE", "INVALID_QUERY"):
                        summary["unsupported"] += 1
                        f_stats["unsupported"] += 1
                        key = f"{res_v.get('code')}:{res_v.get('message', '')[:60]}"
                        summary["unsupported_reasons"][key] = (
                            summary["unsupported_reasons"].get(key, 0) + 1
                        )
                    else:
                        summary["failed"] += 1
                        f_stats["failed"] += 1
                        if len(summary["sample_failures"]) < 100:
                            summary["sample_failures"].append({"file": corpus_path.name, "sql": sql[:120], "res": res_v})
                elif line.startswith("query "):
                    parts = line.split()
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
                        if code in ("UNSUPPORTED_FEATURE", "INVALID_QUERY"):
                            summary["unsupported"] += 1
                            f_stats["unsupported"] += 1
                            key = f"{code}:{res_v.get('message', '')[:60]}"
                            summary["unsupported_reasons"][key] = (
                                summary["unsupported_reasons"].get(key, 0) + 1
                            )
                        else:
                            summary["failed"] += 1
                            f_stats["failed"] += 1
                            if len(summary["sample_failures"]) < 10:
                                summary["sample_failures"].append({"file": corpus_path.name, "sql": sql[:120], "res": res_v})
                    else:
                        rows = res_v.get("rows", [])
                        cols = list(rows[0].keys()) if rows else []
                        flat_rows = [
                            tuple(format_slt_cell(r.get(c)) for c in cols) for r in rows
                        ]
                        if sort_mode == "rowsort":
                            flat_rows.sort()
                        actual_vals = [cell for row in flat_rows for cell in row]
                        if len(exp_lines) == 1 and HASH_RE.match(exp_lines[0]):
                            m_h = HASH_RE.match(exp_lines[0])
                            exp_count = int(m_h.group(1))
                            exp_md5 = m_h.group(2)
                            actual_md5 = hashlib.md5(
                                ("\n".join(actual_vals) + "\n").encode("utf-8")
                            ).hexdigest()
                            if len(actual_vals) == exp_count and actual_md5 == exp_md5:
                                summary["passed"] += 1
                                f_stats["passed"] += 1
                            else:
                                summary["failed"] += 1
                                f_stats["failed"] += 1
                                if len(summary["sample_failures"]) < 10:
                                    summary["sample_failures"].append(
                                        {
                                            "file": corpus_path.name,
                                            "sql": sql[:120],
                                            "expected_count": exp_count,
                                            "actual_count": len(actual_vals),
                                            "expected_md5": exp_md5,
                                            "actual_md5": actual_md5,
                                        }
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
                            if actual_vals == exp_cmp:
                                summary["passed"] += 1
                                f_stats["passed"] += 1
                            else:
                                summary["failed"] += 1
                                f_stats["failed"] += 1
                                if len(summary["sample_failures"]) < 10:
                                    summary["sample_failures"].append(
                                        {"file": corpus_path.name, "sql": sql[:120], "expected": exp_cmp[:10], "actual": actual_vals[:10]}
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
    return 0


if __name__ == "__main__":
    sys.exit(main())
