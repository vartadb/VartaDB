"""TLS-first Python SDK for VartaDB /v1 HTTP JSON API."""

from __future__ import annotations

import json
import socket
import ssl
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any, Dict, Optional


@dataclass
class VartaError(Exception):
    code: str
    message: str
    request_id: str = ""
    status: int = 0

    def __str__(self) -> str:
        return f"VartaError({self.code}): {self.message}"


class VartaClient:
    """Synchronous TLS-first client for VartaDB `/v1`."""

    def __init__(
        self,
        base_url: str,
        ca_cert_path: Optional[str] = None,
        timeout_seconds: float = 30.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout_seconds = timeout_seconds
        self.token: Optional[str] = None

        ctx = ssl.create_default_context(cafile=ca_cert_path)
        try:
            ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        except ValueError:
            ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        self._ssl_context = ctx

    def _request(
        self,
        method: str,
        path: str,
        body: Optional[Dict[str, Any]] = None,
        auth: bool = True,
    ) -> Any:
        headers: Dict[str, str] = {"Accept": "application/json"}
        data: Optional[bytes] = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        if auth:
            if not self.token:
                raise VartaError("UNAUTHENTICATED", "client is not logged in")
            headers["Authorization"] = f"Bearer {self.token}"

        req = urllib.request.Request(
            f"{self.base_url}{path}",
            data=data,
            headers=headers,
            method=method,
        )
        try:
            with urllib.request.urlopen(
                req, timeout=self.timeout_seconds, context=self._ssl_context
            ) as resp:
                raw = resp.read()
                if not raw:
                    return None
                ctype = resp.headers.get("Content-Type", "")
                if "application/json" in ctype:
                    return json.loads(raw.decode("utf-8"))
                return raw.decode("utf-8")
        except urllib.error.HTTPError as exc:
            raw_err = exc.read().decode("utf-8", errors="replace")
            try:
                parsed = json.loads(raw_err)
                raise VartaError(
                    code=parsed.get("code", "INTERNAL"),
                    message=parsed.get("message", raw_err),
                    request_id=parsed.get("request_id", ""),
                    status=exc.code,
                ) from exc
            except json.JSONDecodeError:
                raise VartaError("INTERNAL", raw_err, status=exc.code) from exc
        except (TimeoutError, socket.timeout) as exc:
            raise VartaError("DEADLINE_EXCEEDED", f"request timed out: {exc}") from exc
        except urllib.error.URLError as exc:
            if isinstance(exc.reason, (TimeoutError, socket.timeout)):
                raise VartaError(
                    "DEADLINE_EXCEEDED", f"request timed out: {exc.reason}"
                ) from exc
            raise VartaError("STORAGE_ERROR", f"transport error: {exc.reason}") from exc

    def health(self) -> Dict[str, Any]:
        return self._request("GET", "/v1/health", auth=False)

    def ready(self) -> Dict[str, Any]:
        return self._request("GET", "/v1/ready", auth=False)

    def metrics(self) -> str:
        return self._request("GET", "/v1/metrics", auth=False)

    def login(self, username: str, password: str) -> Dict[str, Any]:
        resp = self._request(
            "POST",
            "/v1/auth/login",
            body={"username": username, "password": password},
            auth=False,
        )
        self.token = resp["token"]
        return resp

    def logout(self) -> None:
        self._request("POST", "/v1/auth/logout")
        self.token = None

    def query(
        self,
        vql: str,
        params: Optional[Dict[str, Any]] = None,
        language: str = "vartaql",
    ) -> Dict[str, Any]:
        if language not in ("vartaql", "sql"):
            raise VartaError("INVALID_QUERY", f"unsupported language '{language}'")
        return self._request(
            "POST",
            "/v1/query",
            body={"vql": vql, "params": params or {}, "language": language},
        )

    def begin_transaction(self) -> str:
        resp = self._request("POST", "/v1/transactions")
        return resp["transaction_id"]

    def txn_query(
        self,
        txn_id: str,
        vql: str,
        params: Optional[Dict[str, Any]] = None,
        language: str = "vartaql",
    ) -> Dict[str, Any]:
        if language not in ("vartaql", "sql"):
            raise VartaError("INVALID_QUERY", f"unsupported language '{language}'")
        return self._request(
            "POST",
            f"/v1/transactions/{txn_id}/query",
            body={"vql": vql, "params": params or {}, "language": language},
        )

    def commit_transaction(
        self, txn_id: str, request_id: Optional[str] = None
    ) -> int:
        body = {"request_id": request_id} if request_id is not None else {}
        resp = self._request(
            "POST", f"/v1/transactions/{txn_id}/commit", body=body
        )
        return int(resp["commit_seq"])

    def rollback_transaction(self, txn_id: str) -> None:
        self._request("POST", f"/v1/transactions/{txn_id}/rollback")

    def lookup_request_id(self, request_id: str) -> Optional[int]:
        encoded = urllib.parse.quote(request_id, safe="")
        resp = self._request("GET", f"/v1/idempotency/{encoded}")
        return resp.get("commit_seq")

    def cdc_since(self, after_seq: int = 0, limit: int = 100) -> Dict[str, Any]:
        return self._request(
            "GET", f"/v1/cdc?after_seq={after_seq}&limit={limit}"
        )
