#!/usr/bin/env python3
import http.server
import json
import subprocess
import sys
import threading
from pathlib import Path

SEEN_DBS = []


class MockHandler(http.server.BaseHTTPRequestHandler):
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

    def do_GET(self):
        SEEN_DBS.append(self.headers.get("X-Varta-Database", ""))
        if self.path == "/v1/health":
            self._send(200, {"status": "ok", "version": "0.1.0-alpha"})
        elif self.path == "/v1/databases":
            self._send(200, {"databases": [{"name": "default", "is_default": True, "ready": True}]})
        elif self.path.startswith("/v1/cdc"):
            self._send(200, {"events": [], "latest_seq": 44})
        else:
            self._send(404, {"code": "NOT_FOUND", "message": "not found"})

    def do_POST(self):
        SEEN_DBS.append(self.headers.get("X-Varta-Database", ""))
        if self.path == "/v1/auth/login":
            self._send(200, {"token": "cpp-tok", "username": "admin"})
        elif self.path == "/v1/query":
            self._send(200, {"kind": "rows", "rows": [{"_id": "u1"}], "total_rows": 1})
        elif self.path == "/v1/transactions":
            self._send(200, {"transaction_id": "tx-cpp-1"})
        elif self.path == "/v1/transactions/tx-cpp-1/commit":
            self._send(200, {"commit_seq": 44})
        elif self.path == "/v1/auth/logout":
            self._send(204)
        else:
            self._send(404, {"code": "NOT_FOUND", "message": "not found"})


def main() -> int:
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockHandler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        cpp_dir = Path(__file__).resolve().parent.parent
        proc = subprocess.run([str(cpp_dir / "test_c_cpp"), str(port)], cwd=cpp_dir, check=False)
        if proc.returncode != 0:
            return proc.returncode
        if "orders" not in SEEN_DBS:
            print("FAIL: X-Varta-Database=orders missing", file=sys.stderr)
            return 1
        return 0
    finally:
        srv.shutdown()
        srv.server_close()


if __name__ == "__main__":
    raise SystemExit(main())
