"""Apache Airflow Provider for VartaDB."""

from __future__ import annotations

from typing import Any, Dict


def get_provider_info() -> Dict[str, Any]:
    """Return provider metadata discovered by Apache Airflow."""
    return {
        "package-name": "apache-airflow-providers-vartadb",
        "name": "VartaDB",
        "description": "TLS-1.3-first VartaDB /v1 Hook, QueryOperator, and CDC Sensor.",
        "versions": ["0.1.0a0"],
        "hook-class-names": ["vartadb_provider.hooks.vartadb.VartaDBHook"],
        "connection-types": [
            {
                "hook-class-name": "vartadb_provider.hooks.vartadb.VartaDBHook",
                "connection-type": "vartadb",
            }
        ],
    }
