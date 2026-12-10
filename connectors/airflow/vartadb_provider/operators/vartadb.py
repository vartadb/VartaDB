"""Airflow Operator executing parameterized VartaQL or SQL statements."""

from __future__ import annotations

from typing import Any, Dict, Optional

from vartadb_provider.hooks.vartadb import VartaDBHook

try:
    from airflow.models import BaseOperator  # type: ignore
except ImportError:  # pragma: no cover
    class BaseOperator:  # type: ignore
        def __init__(self, task_id: str = "", **kwargs: Any) -> None:
            self.task_id = task_id


class VartaDBQueryOperator(BaseOperator):
    """Executes one VartaQL or SQL statement against VartaDB via {@see VartaDBHook}."""

    template_fields = ("statement", "params")

    def __init__(
        self,
        statement: str,
        params: Optional[Dict[str, Any]] = None,
        language: str = "sql",
        vartadb_conn_id: str = "vartadb_default",
        hook: Optional[VartaDBHook] = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(**kwargs)
        self.statement = statement
        self.params = params or {}
        self.language = language
        self.vartadb_conn_id = vartadb_conn_id
        self._hook = hook

    def execute(self, context: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        hook = self._hook or VartaDBHook(vartadb_conn_id=self.vartadb_conn_id)
        try:
            return hook.run_query(self.statement, params=self.params, language=self.language)
        finally:
            if self._hook is None:
                hook.close()
