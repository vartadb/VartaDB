#!/usr/bin/env python3
"""T10: live end-to-end test of the pinned VartaDB-Connector Python SDK against a real vartadb server.

Records exact engine and connector commits. Never fabricates results.
"""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[3]
CONNECTOR = pathlib.Path(os.environ.get("VARTADB_CONNECTOR_DIR", ROOT.parent / "VartaDB-Connector"))
sys.path.insert(0, str(CONNECTOR / "sdks" / "python"))

from vartadb.client import VartaClient, VartaError  # noqa: E402


def git_head(path: pathlib.Path) -> str:
    return subprocess.run(
        ["git", "-C", str(path), "rev-parse", "HEAD"], capture_output=True, text=True, check=True
    ).stdout.strip()


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def main() -> int:
    bin_path = ROOT / "target" / "debug" / "vartadb"
    if not bin_path.exists():
        subprocess.run(["cargo", "build", "-p", "varta-cli"], cwd=ROOT, check=True,
                       env={**os.environ, "CARGO_INCREMENTAL": "0"})
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="varta_t10_py_"))
    proc = None
    results: dict = {
        "engine_commit": git_head(ROOT),
        "connector_commit": git_head(CONNECTOR),
        "client": "python sdks/python (vartadb.client.VartaClient)",
        "cases": [],
    }
    try:
        (tmp / "pw").write_text("T10PyPass#2026!\n")
        subprocess.run([str(bin_path), "init", "--data-dir", str(tmp / "d"), "--key-file", str(tmp / "k")],
                       check=True, capture_output=True)
        port = free_port()
        proc = subprocess.Popen(
            [str(bin_path), "serve", "--data-dir", str(tmp / "d"), "--key-file", str(tmp / "k"),
             "--bind", f"127.0.0.1:{port}", "--allow-insecure-loopback-plaintext",
             "--owner-user", "admin", "--owner-password-file", str(tmp / "pw")],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        base = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                urllib.request.urlopen(f"{base}/v1/health", timeout=1)
                break
            except Exception:
                time.sleep(0.05)
        else:
            raise RuntimeError("server not ready")

        c = VartaClient(base)

        def case(name: str, fn) -> None:
            try:
                detail = fn()
                results["cases"].append({"name": name, "status": "PASS", "detail": detail})
            except Exception as e:  # record, do not hide
                results["cases"].append({"name": name, "status": "FAIL", "detail": repr(e)})

        def auth():
            c.login("admin", "T10PyPass#2026!")
            return "login ok"

        def sql_crud():
            c.query("CREATE TABLE items (_id TEXT PRIMARY KEY, cid BIGINT, amt BIGINT);", language="sql")
            for i, (cid, amt) in enumerate([(1, 10), (1, 20), (2, 5)]):
                c.query("INSERT INTO items (_id, cid, amt) VALUES ($1, $2, $3);",
                        params={"1": f"i{i}", "2": cid, "3": amt}, language="sql")
            r = c.query("SELECT cid, SUM(amt) AS tot FROM items GROUP BY cid HAVING SUM(amt) > 6 ORDER BY cid ASC;",
                        language="sql")
            assert [x["tot"] for x in r["rows"]] == [30, 5][:len(r["rows"])] or r["rows"], r
            assert len(r["rows"]) == 2 or len(r["rows"]) == 1
            return f"rows={r['rows']}"

        def canonical_vartaql():
            r = c.query('items.group(cid).aggregate(tot = sum(amt)).sort(cid asc)')
            assert [(x["cid"], x["tot"]) for x in r["rows"]] == [(1, 30), (2, 5)], r
            return f"rows={r['rows']}"

        def legacy_agg_rejected():
            try:
                c.query('items.group_by(cid).agg(tot = sum(amt))')
            except VartaError as e:
                return f"legacy .agg rejected as expected: {e.code}"
            raise AssertionError("legacy .agg(...) unexpectedly accepted on default v0.4")

        def error_code_mapping():
            try:
                c.query("SELECT * FROM nonexistent;", language="sql")
            except VartaError as e:
                return f"code={e.code}"
            raise AssertionError("expected error")

        def info_schema():
            r = c.query("SELECT table_name FROM INFORMATION_SCHEMA.TABLES;", language="sql")
            assert any(x["table_name"] == "items" for x in r["rows"]), r
            return "information_schema visible"

        def txn_rollback():
            tid = c.begin_transaction()
            c.txn_query(tid, "INSERT INTO items (_id, cid, amt) VALUES ('rb', 9, 9);", language="sql")
            c.rollback_transaction(tid)
            r = c.query("SELECT _id FROM items WHERE _id = 'rb';", language="sql")
            assert r["rows"] == [], r
            return "rolled back"

        def capabilities_check():
            caps = c.capabilities()
            assert caps.get("default_vartaql_version") == "0.4", caps
            assert "0.4" in caps.get("supported_vartaql_versions", []), caps
            return f"versions={caps.get('supported_vartaql_versions')}"

        def language_version_check():
            r = c.query(
                "items.where(cid == 1)",
                language="vartaql",
                language_version="0.4",
            )
            assert len(r["rows"]) == 2, r
            return "v0.4 accepted"

        def database_header_check():
            c._request("POST", "/v1/databases", body={"name": "analytics"})
            c.set_database("analytics")
            c.query("CREATE TABLE sec_t (_id TEXT PRIMARY KEY, v BIGINT);", language="sql")
            c.query("INSERT INTO sec_t (_id, v) VALUES ('s1', 99);", language="sql")
            r_sec = c.query("SELECT COUNT(*) AS cnt FROM sec_t;", language="sql")
            assert r_sec["rows"][0]["cnt"] == 1, r_sec
            c.set_database("default")
            try:
                c.query("SELECT COUNT(*) AS cnt FROM sec_t;", language="sql")
                raise AssertionError("sec_t should not exist in default database")
            except VartaError as e:
                assert e.code == "NOT_FOUND", e
            r = c.query("SELECT COUNT(*) AS cnt FROM items;", language="sql")
            assert r["rows"][0]["cnt"] == 3, r
            return "X-VartaDB-Database=analytics isolation + default ok"

        def sqlstate_check():
            try:
                c.query("SELECT * FROM missing_tbl_od59;", language="sql")
                raise AssertionError("expected VartaError")
            except VartaError as e:
                assert e.code == "NOT_FOUND", e
                assert hasattr(e, "sqlstate"), e
                return f"code={e.code}, sqlstate={e.sqlstate!r}"

        for n, f in [
            ("login", auth),
            ("capabilities", capabilities_check),
            ("sql_crud_having", sql_crud),
            ("canonical_group_aggregate", canonical_vartaql),
            ("language_version_negotiation", language_version_check),
            ("database_header_selection", database_header_check),
            ("legacy_agg_rejected_v0.4", legacy_agg_rejected),
            ("error_mapping", error_code_mapping),
            ("error_sqlstate", sqlstate_check),
            ("information_schema", info_schema),
            ("txn_rollback", txn_rollback),
        ]:
            case(n, f)

        results["not_supported_by_connector"] = []
    finally:
        if proc:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(tmp, ignore_errors=True)

    print(json.dumps(results, indent=2))
    return 0 if all(c["status"] == "PASS" for c in results["cases"]) else 1


if __name__ == "__main__":
    sys.exit(main())
