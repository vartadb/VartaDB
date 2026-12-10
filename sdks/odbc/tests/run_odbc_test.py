#!/usr/bin/env python3
import http.server
import json
import subprocess
import sys
import threading
from pathlib import Path

SEEN_DB_HEADERS = []


class MockVartaHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):  # noqa: A002
        return

    def _send(self, code, payload=None):
        self.send_response(code)
        if payload is not None:
            raw = json.dumps(payload).encode("utf-8")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.end_headers()

    def do_POST(self):
        SEEN_DB_HEADERS.append(self.headers.get("X-Varta-Database", ""))
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8") if length else ""
        if self.path == "/v1/auth/login":
            self._send(200, {"token": "odbc-tok", "username": "admin"})
        elif self.path == "/v1/transactions":
            self._send(200, {"transaction_id": "tx-odbc-1"})
        elif self.path in ("/v1/query", "/v1/transactions/tx-odbc-1/query"):
            if "INSERT" in body:
                self._send(200, {"kind": "mutated", "affected": 3})
            else:
                self._send(
                    200,
                    {
                        "kind": "rows",
                        "rows": [
                            {"_id": "u1", "age": 33},
                            {"_id": "u2", "age": None},
                        ],
                        "total_rows": 2,
                    },
                )
        elif self.path == "/v1/transactions/tx-odbc-1/commit":
            self._send(200, {"commit_seq": 101})
        elif self.path == "/v1/auth/logout":
            self._send(204)
        else:
            self._send(404, {"code": "NOT_FOUND", "message": "not found"})


def main() -> int:
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockVartaHandler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        odbc_dir = Path(__file__).resolve().parent.parent
        proc = subprocess.run([str(odbc_dir / "test_odbc"), str(port)], cwd=odbc_dir, check=False)
        if proc.returncode != 0:
            return proc.returncode
        if "sales" not in SEEN_DB_HEADERS:
            print("FAIL: X-Varta-Database=sales missing", file=sys.stderr)
            return 1
        return 0
    finally:
        srv.shutdown()
        srv.server_close()


if __name__ == "__main__":
    raise SystemExit(main())
