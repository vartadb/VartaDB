# VartaDB Tableau Connector (`connectors/tableau`)

Paket **Tableau Connector SDK** (`vartadb_jdbc`) yang menghubungkan Tableau Desktop / Tableau Server ke VartaDB melalui driver JDBC Type-4 ([sdks/jdbc/](../../sdks/jdbc/README.md)) di atas TLS 1.3 HTTPS `/v1`.

## Cara Pakai

1. Build & gabungkan `vartadb-client-0.1.0-alpha.jar` dan `vartadb-jdbc-0.1.0-alpha.jar` ke folder `Drivers/` Tableau (`~/Library/Tableau/Drivers` di macOS).
2. Paketkan atau muat folder `connectors/tableau/` ke Tableau Connector SDK (`taco` CLI / `-DConnectPluginsPath=...`).
3. Masukkan host, port (`7443`), database (`default` atau nama database lain), kredensial, serta path `CaCert` opsional.

Alternatif tanpa `.taco`: Tableau juga bisa terhubung lewat **Other Databases (ODBC)** menggunakan driver native [sdks/odbc/](../../sdks/odbc/README.md).
