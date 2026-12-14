#!/usr/bin/env python3
"""VF-029: Executes independent SQL fixtures and SQLite3 differential tests against VartaDB."""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[3]
FIXTURES_PATH = ROOT / "tools" / "varf" / "fixtures" / "sql_s2_independent_fixtures.json"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_json(url: str, payload: dict | None = None, token: str | None = None) -> tuple[int, dict]:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data is not None else "GET")
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read().decode("utf-8"))


def find_vartadb_bin() -> pathlib.Path:
    for p in [
        ROOT / "target" / "debug" / "vartadb",
        ROOT / "target" / "release" / "vartadb",
    ]:
        if p.exists():
            return p
    subprocess.run(
        ["cargo", "build", "-p", "varta-cli"],
        cwd=ROOT,
        env={**os.environ, "CARGO_INCREMENTAL": "0"},
        check=True,
    )
    return ROOT / "target" / "debug" / "vartadb"


def normalize_rows(rows: list[dict], cols: list[str]) -> list[tuple]:
    out = []
    for r in rows:
        tup = []
        for c in cols:
            v = r.get(c, None)
            tup.append(v)
        out.append(tuple(tup))
    return out


def main() -> int:
    bin_path = find_vartadb_bin()
    tmpdir = pathlib.Path(tempfile.mkdtemp(prefix="varta_vf029_"))
    proc = None
    try:
        data_dir = tmpdir / "data"
        key_file = tmpdir / "master.key"
        pw_file = tmpdir / "owner.pw"
        pw_file.write_text("Vf029OwnerPass#2026!\n", encoding="utf-8")

        subprocess.run(
            [str(bin_path), "init", "--data-dir", str(data_dir), "--key-file", str(key_file)],
            check=True,
            capture_output=True,
        )
        port = free_port()
        bind_addr = f"127.0.0.1:{port}"
        base_url = f"http://{bind_addr}"
        proc = subprocess.Popen(
            [
                str(bin_path),
                "serve",
                "--data-dir",
                str(data_dir),
                "--key-file",
                str(key_file),
                "--bind",
                bind_addr,
                "--allow-insecure-loopback-plaintext",
                "--owner-user",
                "admin",
                "--owner-password-file",
                str(pw_file),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        for _ in range(100):
            try:
                st, _ = http_json(f"{base_url}/v1/health")
                if st == 200:
                    break
            except Exception:
                time.sleep(0.05)
        else:
            raise RuntimeError("vartadb serve did not become ready")

        st, login_res = http_json(
            f"{base_url}/v1/auth/login",
            {"username": "admin", "password": "Vf029OwnerPass#2026!"},
        )
        assert st == 200, f"login failed: {login_res}"
        token = login_res["token"]

        def varta_sql(sql: str) -> tuple[int, dict]:
            return http_json(
                f"{base_url}/v1/query",
                {"vql": sql, "params": {}, "language": "sql"},
                token=token,
            )

        # 1. Seed schema for sql_s2_independent_fixtures.json + differential SQLite3 oracle
        setup_stmts = [
            "CREATE TABLE orders (_id TEXT PRIMARY KEY, cid BIGINT, amt BIGINT, status TEXT);",
            "CREATE TABLE staff (_id TEXT PRIMARY KEY, name TEXT, dept TEXT);",
            "CREATE TABLE accounts (_id TEXT PRIMARY KEY, bal BIGINT);",
            "INSERT INTO orders (_id, cid, amt, status) VALUES ('o1', 1, 150, 'paid');",
            "INSERT INTO orders (_id, cid, amt, status) VALUES ('o2', 1, 120, 'paid');",
            "INSERT INTO orders (_id, cid, amt, status) VALUES ('o3', 2, 80, 'open');",
            "INSERT INTO orders (_id, cid, amt, status) VALUES ('o4', NULL, 300, 'paid');",
            "INSERT INTO staff (_id, name, dept) VALUES ('s1', 'Ayu', 'ENG');",
            "INSERT INTO staff (_id, name, dept) VALUES ('s2', 'Budi', NULL);",
            "INSERT INTO staff (_id, name, dept) VALUES ('s3', 'Citra', 'FIN');",
            "INSERT INTO accounts (_id, bal) VALUES ('a1', 100);",
        ]
        sqlite_conn = sqlite3.connect(":memory:")
        sqlite_cur = sqlite_conn.cursor()
        for s in setup_stmts:
            st_v, res_v = varta_sql(s)
            assert st_v == 200, f"setup failed on VartaDB: {s} -> {res_v}"
            sqlite_cur.execute(s.replace("BIGINT", "INTEGER"))

        # 2. Execute all fixtures in sql_s2_independent_fixtures.json
        fixtures = json.loads(FIXTURES_PATH.read_text(encoding="utf-8"))
        for case in fixtures["cases"]:
            st_v, res_v = varta_sql(case["sql"])
            if "expected_error" in case:
                assert st_v != 200, f"{case['case_id']} unexpectedly succeeded: {res_v}"
                assert res_v.get("code") == case["expected_error"], (
                    f"{case['case_id']} expected {case['expected_error']}, got {res_v}"
                )
            else:
                assert st_v == 200, f"{case['case_id']} failed: {res_v}"
            print(f"[VF-029 FIXTURE] {case['case_id']}: PASS")

        # 3. Differential SQLite3 vs VartaDB checks (independent reference oracle)
        diff_queries = [
            ("SELECT _id, amt FROM orders WHERE status = 'paid' AND amt >= 120 ORDER BY _id ASC;", ["_id", "amt"]),
            ("SELECT cid, SUM(amt) AS tot FROM orders GROUP BY cid HAVING SUM(amt) > 200 ORDER BY cid ASC NULLS FIRST;", ["cid", "tot"]),
            ("SELECT DISTINCT status FROM orders ORDER BY status ASC;", ["status"]),
            ("SELECT _id, COALESCE(dept, 'NONE') AS d FROM staff ORDER BY _id ASC;", ["_id", "d"]),
            ("SELECT _id FROM orders WHERE status LIKE 'pa%';", ["_id"]),
            ("WITH paid AS (SELECT cid, amt FROM orders WHERE status = 'paid') SELECT cid, COUNT(*) AS cnt FROM paid GROUP BY cid ORDER BY cid ASC NULLS FIRST;", ["cid", "cnt"]),
            ("SELECT _id FROM orders WHERE cid IN (SELECT cid FROM orders WHERE amt = 150) ORDER BY _id ASC;", ["_id"]),
            ("SELECT _id FROM staff LIMIT 2 OFFSET 1;", ["_id"]),
            ("SELECT cid FROM orders UNION ALL SELECT cid FROM orders;", ["cid"]),
            ("SELECT cid FROM orders INTERSECT SELECT cid FROM orders WHERE status = 'paid';", ["cid"]),
            ("SELECT cid FROM orders EXCEPT SELECT cid FROM orders WHERE status = 'open';", ["cid"]),
            ("SELECT d._id, d.amt FROM (SELECT _id, amt, status FROM orders WHERE amt >= 100) AS d WHERE d.status = 'paid' ORDER BY d._id ASC;", ["_id", "amt"]),
            ("SELECT t.cid, t.tot FROM (SELECT cid, SUM(amt) AS tot FROM orders GROUP BY cid) AS t WHERE t.tot >= 150 ORDER BY t.cid ASC NULLS FIRST;", ["cid", "tot"]),
        ]
        for sql, cols in diff_queries:
            st_v, res_v = varta_sql(sql)
            assert st_v == 200, f"VartaDB diff query failed: {sql} -> {res_v}"
            v_rows = normalize_rows(res_v["rows"], cols)

            s_rows = [tuple(row) for row in sqlite_cur.execute(sql).fetchall()]
            if "ORDER BY" not in sql:
                assert sorted(v_rows, key=lambda x: str(x)) == sorted(s_rows, key=lambda x: str(x)), (
                    f"Diff mismatch (unordered) for {sql}:\nVartaDB={v_rows}\nSQLite3={s_rows}"
                )
            else:
                assert v_rows == s_rows, (
                    f"Diff mismatch (ordered) for {sql}:\nVartaDB={v_rows}\nSQLite3={s_rows}"
                )
            print(f"[VF-029 SQLITE3 DIFF] {sql[:60]}...: PASS ({len(v_rows)} rows)")

        print("VF-029 independent fixtures & SQLite3 differential suite: ALL PASS")
        return 0
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(tmpdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
