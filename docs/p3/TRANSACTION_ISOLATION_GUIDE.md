# Track G — VartaDB Transaction & Isolation Guide

## 1. Isolation Compatibility Matrix
| Surface | `SnapshotIsolation` (Default) | `Serializable` (`M15`, `ADR-0018`) | Status |
| --- | --- | --- | --- |
| Rust Engine (`Session::begin_with_isolation`) | Supported | Supported (`SQLSTATE 40001`) | `IMPLEMENTED & TESTED` |
| HTTP API (`POST /v1/transactions` + `/v1/capabilities`) | Supported | Supported (`serializable_isolation: true`) | `IMPLEMENTED & TESTED` |
| Rust SDK (`varta-client`) | Supported | `begin_transaction_with_isolation` | `IMPLEMENTED & TESTED` |
| Python SDK (`p3/m15-connector-ssi`) | Supported | `begin_transaction(isolation_level=...)`, `run_serializable` | `IMPLEMENTED & TESTED_LOCALLY` |
| TS / Go / Java / PHP SDKs (`p3/m15-connector-ssi`) | Supported | Implemented (`40001` + retry) | `IMPLEMENTED` *(CI E2E pending)* |
| `VartaDB-Studio` (`p3/m15-studio-ssi`) | Supported | `serializable_isolation` cap + `begin_transaction_with_isolation` | `IMPLEMENTED` *(live `SsiStats` HTTP endpoint gap)* |
| SQL (`SET TRANSACTION ISOLATION LEVEL SERIALIZABLE`) | N/A | Via `Session` / HTTP `isolation_level` (SQL `SET TRANSACTION` syntax planned) | `PLANNED` (`SQL` syntax) |
| VartaQL (`BEGIN SERIALIZABLE`) | N/A | Via `Session` / HTTP `isolation_level` (VartaQL `BEGIN SERIALIZABLE` syntax planned) | `PLANNED` (`VartaQL` syntax) |
| Unified CLI (`--isolation`) | Default | HTTP `isolation_level` flag planned | `PLANNED` |
