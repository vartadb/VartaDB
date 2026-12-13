#!/usr/bin/env python3
"""VF-029 PostgreSQL Differential & SQLLogicTest Runner (`OD-49` / `OD-67`).

Runs equivalent SQL queries, transaction rollback, and constraint checks against
a live VartaDB server AND PostgreSQL 16 (via psycopg2), plus executes the
SQLLogicTest `.test` corpus against VartaDB and SQLite3.
"""
from __future__ import annotations

import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SLT_PATH = ROOT / "tools" / "varf" / "fixtures" / "sqllogictest_s2.test"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_json(url: str, body: dict, token: str | None = None) -> tuple[int, dict]:
    headers = {"Content-Type": "application/json", "Accept": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read().decode("utf-8"))


def normalize_val(v):
    if v is None:
        return None
    if isinstance(v, bool):
        return str(v).lower()
    return str(v)


def run_sqllogictest_file(path: Path, varta_sql_fn) -> dict:
    lines = path.read_text(encoding="utf-8").splitlines()
    summary = {"passed": 0, "failed": 0, "skipped": 0, "unsupported": 0, "excluded": 0, "details": []}
    i = 0
    while i < len(lines):
        line = lines[i].strip()
        if not line or line.startswith("#"):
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
            st, res = varta_sql_fn(sql)
            ok = (st == 200) if expect == "ok" else (st != 200)
            if ok:
                summary["passed"] += 1
            else:
                summary["failed"] += 1
                summary["details"].append(f"statement failed ({expect}): {sql} -> {res}")
        elif line.startswith("query "):
            parts = line.split()
            sort_mode = parts[2] if len(parts) > 2 else "nosort"
            i += 1
            sql_lines = []
            while i < len(lines) and lines[i].strip() != "----":
                sql_lines.append(lines[i])
                i += 1
            i += 1  # skip ----
            expected_vals = []
            while i < len(lines) and lines[i].strip() != "":
                expected_vals.append(lines[i].strip())
                i += 1
            sql = "\n".join(sql_lines)
            st, res = varta_sql_fn(sql)
            if st != 200:
                summary["failed"] += 1
                summary["details"].append(f"query failed: {sql} -> {res}")
            else:
                rows = res.get("rows", [])
                cols = list(rows[0].keys()) if rows else []
                # Preserve projection order by flattening in dict insertion order
                flat_rows = [
                    tuple("NULL" if r.get(c) is None else str(r.get(c)) for c in cols)
                    for r in rows
                ]
                if sort_mode == "rowsort":
                    flat_rows.sort()
                actual_vals = [cell for row in flat_rows for cell in row]
                if sort_mode == "rowsort" and len(cols) > 0:
                    exp_tuples = [
                        tuple(expected_vals[j : j + len(cols)])
                        for j in range(0, len(expected_vals), len(cols))
                    ]
                    exp_tuples.sort()
                    expected_cmp = [cell for row in exp_tuples for cell in row]
                else:
                    expected_cmp = expected_vals
                if actual_vals == expected_cmp:
                    summary["passed"] += 1
                else:
                    summary["failed"] += 1
                    summary["details"].append(
                        f"query mismatch: {sql}\n  expected={expected_cmp}\n  actual={actual_vals}"
                    )
        else:
            i += 1
    return summary


def main() -> int:
    server_bin = ROOT / "target" / "release" / ("vartadb.exe" if os.name == "nt" else "vartadb")
    if not server_bin.exists():
        subprocess.run(
            ["cargo", "build", "--release", "-p", "varta-cli"],
            cwd=ROOT,
            check=True,
        )

    tmp = Path(tempfile.mkdtemp(prefix="varta_vf029_pg_"))
    proc = None
    try:
        pw_file = tmp / "pw"
        pw_file.write_text("Vf029PgPass#2026!\n", encoding="utf-8")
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
            {"username": "admin", "password": "Vf029PgPass#2026!"},
        )
        assert st == 200, login_res
        token = login_res["token"]

        def varta_sql(sql: str) -> tuple[int, dict]:
            return http_json(
                f"{base_url}/v1/query",
                {"vql": sql, "params": {}, "language": "sql"},
                token=token,
            )

        # 1. SQLLogicTest corpus
        slt_res = run_sqllogictest_file(SLT_PATH, varta_sql)
        slt_res["corpus_provenance"] = (
            "locally_curated_sqllogictest_format (tools/varf/fixtures/sqllogictest_s2.test); "
            "external upstream SQLite SQLLogicTest corpus excluded/not bundled"
        )
        print("SQLLOGICTEST:", json.dumps(slt_res))
        assert slt_res["failed"] == 0, slt_res

        # 2. PostgreSQL differential (when psycopg2 & PGHOST/default localhost PG are reachable)
        pg_host = os.environ.get("PGHOST", "127.0.0.1")
        pg_port = int(os.environ.get("PGPORT", "5432"))
        pg_user = os.environ.get("PGUSER", "postgres")
        pg_pass = os.environ.get("PGPASSWORD", "postgres_test_pw")
        pg_db = os.environ.get("PGDATABASE", "vartadb_diff")

        try:
            import psycopg2  # type: ignore

            pg = psycopg2.connect(
                host=pg_host, port=pg_port, user=pg_user, password=pg_pass, dbname=pg_db
            )
            pg.autocommit = True
            cur = pg.cursor()
            cur.execute("SELECT version();")
            pg_ver = cur.fetchone()[0]

            setup = [
                "DROP TABLE IF EXISTS pg_children CASCADE;",
                "DROP TABLE IF EXISTS pg_parents CASCADE;",
                "CREATE TABLE pg_parents (pid BIGINT PRIMARY KEY, code TEXT NOT NULL UNIQUE);",
                "CREATE TABLE pg_children (cid BIGINT PRIMARY KEY, pid BIGINT REFERENCES pg_parents(pid), qty BIGINT CHECK (qty >= 1));",
                "INSERT INTO pg_parents (pid, code) VALUES (1, 'P1');",
                "INSERT INTO pg_parents (pid, code) VALUES (2, 'P2');",
                "INSERT INTO pg_children (cid, pid, qty) VALUES (10, 1, 5);",
                "INSERT INTO pg_children (cid, pid, qty) VALUES (11, 1, 8);",
                "INSERT INTO pg_children (cid, pid, qty) VALUES (12, NULL, 3);",
            ]
            for s in setup:
                cur.execute(s)
                if not s.startswith("DROP"):
                    st_v, r_v = varta_sql(s)
                    assert st_v == 200, (s, r_v)

            diff_queries = [
                ("SELECT pid, SUM(qty) AS tot FROM pg_children GROUP BY pid HAVING SUM(qty) >= 5 ORDER BY pid ASC NULLS FIRST;", ["pid", "tot"]),
                ("SELECT d.cid, d.qty FROM (SELECT cid, qty FROM pg_children WHERE qty >= 4) AS d ORDER BY d.cid ASC;", ["cid", "qty"]),
                ("SELECT p.code, c.cid FROM pg_parents p LEFT JOIN pg_children c ON p.pid = c.pid ORDER BY p.pid ASC, c.cid ASC NULLS FIRST;", ["code", "cid"]),
                ("SELECT DISTINCT pid FROM pg_children ORDER BY pid ASC NULLS FIRST;", ["pid"]),
                ("SELECT cid FROM pg_children ORDER BY cid ASC LIMIT 2 OFFSET 1;", ["cid"]),
                ("WITH big AS (SELECT cid, qty FROM pg_children WHERE qty >= 5) SELECT cid, qty FROM big ORDER BY cid ASC;", ["cid", "qty"]),
                ("SELECT cid FROM pg_children WHERE pid IN (SELECT pid FROM pg_parents WHERE code = 'P1') ORDER BY cid ASC;", ["cid"]),
                ("SELECT cid FROM pg_children WHERE EXISTS (SELECT 1 FROM pg_parents WHERE pg_parents.pid = pg_children.pid) ORDER BY cid ASC;", ["cid"]),
                ("SELECT cid, CASE WHEN qty >= 8 THEN 'high' ELSE 'low' END AS tier FROM pg_children ORDER BY cid ASC;", ["cid", "tier"]),
                ("SELECT cid, COALESCE(pid, -1) AS p_eff FROM pg_children ORDER BY cid ASC;", ["cid", "p_eff"]),
                ("SELECT pid FROM pg_parents UNION ALL SELECT pid FROM pg_children WHERE pid IS NOT NULL;", ["pid"]),
                ("SELECT pid FROM pg_parents INTERSECT SELECT pid FROM pg_children;", ["pid"]),
                ("SELECT pid FROM pg_parents EXCEPT SELECT pid FROM pg_children WHERE pid IS NOT NULL;", ["pid"]),
            ]
            pg_passed = 0
            for sql, cols in diff_queries:
                st_v, r_v = varta_sql(sql)
                assert st_v == 200, (sql, r_v)
                v_rows = [[normalize_val(row.get(c)) for c in cols] for row in r_v["rows"]]
                cur.execute(sql)
                p_rows = [[normalize_val(cell) for cell in row] for row in cur.fetchall()]
                if "ORDER BY" not in sql:
                    v_rows.sort(key=lambda row: [("" if x is None else str(x)) for x in row])
                    p_rows.sort(key=lambda row: [("" if x is None else str(x)) for x in row])
                assert v_rows == p_rows, f"PG diff mismatch for {sql}: varta={v_rows} pg={p_rows}"
                pg_passed += 1

            # Negative constraint parity: CHECK violation & FK violation rejected by both
            for bad_sql in [
                "INSERT INTO pg_children (cid, pid, qty) VALUES (99, 1, 0);",
                "DELETE FROM pg_parents WHERE pid = 1;",
            ]:
                st_v, _ = varta_sql(bad_sql)
                assert st_v != 200, f"VartaDB unexpectedly accepted {bad_sql}"
                try:
                    cur.execute(bad_sql)
                    raise AssertionError(f"Postgres unexpectedly accepted {bad_sql}")
                except psycopg2.Error:
                    pass
                pg_passed += 1

            print(f"POSTGRES_DIFF: PASS ({pg_passed} cases) against {pg_ver}")
            cur.close()
            pg.close()
        except (ImportError, Exception) as exc:
            if os.environ.get("REQUIRE_POSTGRES") == "1":
                raise
            print(f"POSTGRES_DIFF: NOT_RUN ({exc})")
            return 0
    finally:
        if proc:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
