import io
import json
import socket
import unittest
import urllib.error
from unittest.mock import patch

from vartadb import VartaClient, VartaError


class _FakeResponse:
    def __init__(self, payload: dict, content_type: str = "application/json") -> None:
        self._raw = json.dumps(payload).encode("utf-8")
        self.headers = {"Content-Type": content_type}

    def read(self) -> bytes:
        return self._raw

    def __enter__(self) -> "_FakeResponse":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        return None


class TestVartaClient(unittest.TestCase):
    def test_requires_login_before_query(self) -> None:
        client = VartaClient("https://127.0.0.1:7443")
        with self.assertRaises(VartaError) as ctx:
            client.query("users.select(_id)")
        self.assertEqual(ctx.exception.code, "UNAUTHENTICATED")

    def test_rejects_unsupported_language(self) -> None:
        client = VartaClient("https://127.0.0.1:7443")
        client.token = "tok"
        with self.assertRaises(VartaError) as ctx:
            client.query("SELECT 1", language="cypher")
        self.assertEqual(ctx.exception.code, "INVALID_QUERY")

    def test_sql_and_vartaql_parameter_binding_payloads(self) -> None:
        client = VartaClient("https://127.0.0.1:7443")
        client.token = "tok"
        captured = []

        def fake_urlopen(req, timeout=None, context=None):
            captured.append(
                (req.full_url, json.loads(req.data.decode("utf-8")))
            )
            return _FakeResponse({"kind": "rows", "rows": [], "total_rows": 0})

        with patch("urllib.request.urlopen", side_effect=fake_urlopen):
            client.query(
                "SELECT name FROM users WHERE age >= $1",
                params={"1": 25},
                language="sql",
            )
            client.txn_query(
                "tx-1",
                "users.where(age >= $min).select(name)",
                params={"min": 25},
                language="vartaql",
            )

        self.assertEqual(captured[0][1]["language"], "sql")
        self.assertEqual(captured[0][1]["params"], {"1": 25})
        self.assertEqual(captured[1][1]["language"], "vartaql")
        self.assertEqual(captured[1][1]["params"], {"min": 25})

    def test_timeout_and_http_error_mapping(self) -> None:
        client = VartaClient("https://127.0.0.1:7443", timeout_seconds=0.01)
        client.token = "tok"

        with patch("urllib.request.urlopen", side_effect=socket.timeout("timed out")):
            with self.assertRaises(VartaError) as ctx:
                client.query("users.select(_id)")
            self.assertEqual(ctx.exception.code, "DEADLINE_EXCEEDED")

        err_body = io.BytesIO(
            json.dumps(
                {
                    "code": "UNKNOWN_FIELD",
                    "message": "unknown sort field 'bogus'",
                    "request_id": "req-99",
                }
            ).encode("utf-8")
        )
        http_err = urllib.error.HTTPError(
            "https://127.0.0.1:7443/v1/query", 400, "Bad Request", {}, err_body
        )
        with patch("urllib.request.urlopen", side_effect=http_err):
            with self.assertRaises(VartaError) as ctx:
                client.query("users.sort(bogus)")
            self.assertEqual(ctx.exception.code, "UNKNOWN_FIELD")
            self.assertEqual(ctx.exception.request_id, "req-99")
            self.assertEqual(ctx.exception.status, 400)


if __name__ == "__main__":
    unittest.main()
