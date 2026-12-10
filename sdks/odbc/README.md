# VartaDB Native ODBC 3.x Driver (`sdks/odbc`)

Portable C11 ODBC 3.x shared library (`libvartadb_odbc.dylib` / `.so`) communicating exclusively with the VartaDB `/v1` HTTPS JSON API over `libcurl` (TLS 1.3 minimum, strict peer & host verification).

## Connection String

```text
Server=https://127.0.0.1:7443;Database=default;UID=admin;PWD=secret;CaCert=/path/to/server.crt;Language=sql;TimeoutMs=15000;
```

- Rejects plaintext `http://` for non-loopback hosts (`SQLSTATE 08001`).
- Supports `SQLAllocHandle`, `SQLDriverConnect`, `SQLConnect`, `SQLDisconnect`, `SQLExecDirect`, `SQLPrepare`, `SQLExecute`, `SQLNumResultCols`, `SQLDescribeCol`, `SQLRowCount`, `SQLFetch`, `SQLGetData`, `SQLSetConnectAttr(SQL_ATTR_AUTOCOMMIT)`, `SQLEndTran(SQL_COMMIT|SQL_ROLLBACK)`, `SQLGetDiagRec`, `SQLGetInfo`.

## Build & Test (macOS Homebrew / Linux)

```sh
cd sdks/odbc
make
make test
```

See [odbcinst.ini.example](odbcinst.ini.example) and [odbc.ini.example](odbc.ini.example) for `unixODBC` registration.
