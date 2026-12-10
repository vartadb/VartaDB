"""Airflow Hook wrapping VartaDB TLS-first Python SDK."""

from __future__ import annotations

import urllib.parse
from typing import Any, Dict, Optional

from vartadb.client import VartaClient, VartaError

try:
    from airflow.hooks.base import BaseHook  # type: ignore
except ImportError:  # pragma: no cover - allows standalone tests without Airflow installed
    class BaseHook:  # type: ignore
        """Minimal BaseHook stand-in when apache-airflow is not installed."""

        @classmethod
        def get_connection(cls, conn_id: str) -> Any:
            raise RuntimeError(f"Airflow BaseHook unavailable for conn_id={conn_id}")


class VartaDBHook(BaseHook):
    """Connects Apache Airflow tasks to VartaDB `/v1` over HTTPS/TLS 1.3."""

    conn_name_attr = "vartadb_conn_id"
    default_conn_name = "vartadb_default"
    conn_type = "vartadb"
    hook_name = "VartaDB"

    def __init__(
        self,
        vartadb_conn_id: str = "vartadb_default",
        base_url: Optional[str] = None,
        username: Optional[str] = None,
        password: Optional[str] = None,
        ca_cert_path: Optional[str] = None,
        database: str = "default",
        timeout_seconds: float = 30.0,
    ) -> None:
        self.vartadb_conn_id = vartadb_conn_id
        self._explicit_base_url = base_url
        self._explicit_username = username
        self._explicit_password = password
        self._ca_cert_path = ca_cert_path
        self._database = database
        self._timeout_seconds = timeout_seconds
        self._client: Optional[VartaClient] = None

    @staticmethod
    def _validate_base_url(url: str) -> str:
        clean = url.strip().rstrip("/")
        parsed = urllib.parse.urlparse(clean)
        host = (parsed.hostname or "").lower()
        if parsed.scheme == "http" and host not in ("127.0.0.1", "localhost", "::1"):
            raise VartaError("08001", f"plaintext http prohibited for non-loopback host '{host}'")
        if parsed.scheme not in ("https", "http"):
            raise VartaError("INVALID_QUERY", f"unsupported scheme '{parsed.scheme}'")
        return clean

    def get_conn(self) -> VartaClient:
        if self._client is not None:
            return self._client

        if self._explicit_base_url:
            base_url = self._validate_base_url(self._explicit_base_url)
            username = self._explicit_username
            password = self._explicit_password or ""
            ca_cert = self._ca_cert_path
            timeout = self._timeout_seconds
        else:
            conn = self.get_connection(self.vartadb_conn_id)
            extra = conn.extra_dejson if hasattr(conn, "extra_dejson") else {}
            scheme = extra.get("scheme", "https")
            port = conn.port or 7443
            base_url = self._validate_base_url(f"{scheme}://{conn.host}:{port}")
            username = conn.login
            password = conn.password or ""
            ca_cert = extra.get("ca_cert_path") or self._ca_cert_path
            timeout = float(extra.get("timeout_seconds", self._timeout_seconds))

        client = VartaClient(base_url, ca_cert_path=ca_cert, timeout_seconds=timeout)
        if username:
            client.login(username, password)
        self._client = client
        return client

    def run_query(
        self,
        statement: str,
        params: Optional[Dict[str, Any]] = None,
        language: str = "sql",
    ) -> Dict[str, Any]:
        client = self.get_conn()
        return client.query(statement, params=params or {}, language=language)

    def poll_cdc(self, after_seq: int = 0, limit: int = 100) -> Dict[str, Any]:
        client = self.get_conn()
        return client.cdc_since(after_seq=after_seq, limit=limit)

    def close(self) -> None:
        if self._client is not None and self._client.token:
            try:
                self._client.logout()
            finally:
                self._client = None
