"""Airflow Sensor polling VartaDB `/v1/cdc` until new committed changes arrive."""

from __future__ import annotations

from typing import Any, Dict, Optional

from vartadb_provider.hooks.vartadb import VartaDBHook

try:
    from airflow.sensors.base import BaseSensorOperator  # type: ignore
except ImportError:  # pragma: no cover
    class BaseSensorOperator:  # type: ignore
        def __init__(self, task_id: str = "", **kwargs: Any) -> None:
            self.task_id = task_id


class VartaDBCdcSensor(BaseSensorOperator):
    """Pokes `/v1/cdc?after_seq=...` and succeeds once at least one committed event appears."""

    def __init__(
        self,
        after_seq: int = 0,
        limit: int = 100,
        vartadb_conn_id: str = "vartadb_default",
        hook: Optional[VartaDBHook] = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.after_seq = after_seq
        self.limit = limit
        self.vartadb_conn_id = vartadb_conn_id
        self._hook = hook

    def poke(self, context: Optional[Dict[str, Any]] = None) -> bool:
        hook = self._hook or VartaDBHook(vartadb_conn_id=self.vartadb_conn_id)
        resp = hook.poll_cdc(after_seq=self.after_seq, limit=self.limit)
        return len(resp.get("events", [])) > 0
