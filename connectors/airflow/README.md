# VartaDB Apache Airflow Provider (`connectors/airflow`)

Provider resmi Apache Airflow (`VartaDBHook`, `VartaDBQueryOperator`, `VartaDBCdcSensor`) yang membungkus Python SDK ([sdks/python/](../../sdks/python/vartadb/client.py)) di atas TLS 1.3 HTTPS `/v1`.

## Run Tests

```sh
PYTHONPATH=sdks/python:connectors/airflow python3 -m unittest discover -s connectors/airflow/tests -v
```
