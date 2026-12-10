"""Unit tests for VartaDB Airflow Provider (Hook, QueryOperator, CDC Sensor)."""

from __future__ import annotations

import http.server
import json
import threading
import unittest

from vartadb.client import VartaError
from vartadb_provider import get_provider_info
from vartadb_provider.hooks.vartadb import VartaDBHook
from vartadb_provider.operators.vartadb import VartaDBQueryOperator
from vartadb_provider.sensors.vartadb import VartaDBCdcSensor


class _MockHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return

    def _send(self, code: int, payload: object = None) -> None:
        self.send_response(code)
        if payload is not None:
            raw = json.dumps(payload).encode("utf-8")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
        else:
            self.end_headers()

    def do_GET(self) -> None:
        if self.path.startswith("/v1/cdc?after_seq=0"):
            self._send(200, {"events": [{"seq": 1, "collection": "orders", "id": "o1", "op": "put"}], "latest_seq": 1})
        else:
            self._send(200, {"events": [], "latest_seq": 1})

    def do_POST(self) -> None:
        if self.path == "/v1/auth/login":
            self._send(200, {"token": "airflow-tok", "username": "airflow"})
        elif self.path == "/v1/query":
            self._send(200, {"kind": "rows", "rows": [{"_id": "o1"}], "total_rows": 1})
        elif self.path == "/v1/auth/logout":
            self._send(204)
        else:
            self._send(404, {"code": "NOT_FOUND", "message": "not found"})


class VartaAirflowProviderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _MockHandler)
        cls.base_url = f"http://127.0.0.1:{cls.srv.server_address[1]}"
        cls.thread = threading.Thread(target=cls.srv.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.srv.shutdown()
        cls.srv.server_close()

    def test_provider_info_and_non_loopback_plaintext_rejected(self) -> None:
        info = get_provider_info()
        self.assertEqual(info["name"], "VartaDB")
        with self.assertRaises(VartaError) as ctx:
            VartaDBHook(base_url="http://prod-db.internal:7443").get_conn()
        self.assertEqual(ctx.exception.code, "08001")

    def test_operator_and_cdc_sensor(self) -> None:
        hook = VartaDBHook(base_url=self.base_url, username="airflow", password="pw")
        op = VartaDBQueryOperator(
            task_id="q1",
            statement="SELECT _id FROM orders",
            language="sql",
            hook=hook,
        )
        res = op.execute({})
        self.assertEqual(res["total_rows"], 1)

        sensor_hit = VartaDBCdcSensor(task_id="cdc_hit", after_seq=0, hook=hook)
        self.assertTrue(sensor_hit.poke({}))

        sensor_empty = VartaDBCdcSensor(task_id="cdc_empty", after_seq=1, hook=hook)
        self.assertFalse(sensor_empty.poke({}))
        hook.close()


if __name__ == "__main__":
    unittest.main()
