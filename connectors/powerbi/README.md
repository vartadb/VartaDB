# VartaDB Power BI Connector (`connectors/powerbi`)

Menghubungkan **Microsoft Power BI Desktop** ke VartaDB melalui dua opsi resmi (keduanya berbicara ke `/v1` over HTTPS/TLS 1.3):

1. **Power Query M Custom Connector ([VartaDB.pq](VartaDB.pq)):**
   - Autentikasi `UsernamePassword` -> `POST /v1/auth/login` (menolak `http://` non-loopback).
   - Menjelajahi koleksi secara otomatis lewat `GET /v1/catalog` (`VartaDB.Contents(serverUrl, database)`).
   - Menjalankan query SQL atau VartaQL dengan `VartaDB.Query(serverUrl, statement, language, database)` dan mendukung multi-database (`X-Varta-Database`).
   - Build `.mez` menggunakan Power Query SDK (`MakePQX` / Visual Studio) lalu salin ke `%USERPROFILE%\Documents\Power BI Desktop\Custom Connectors\`.
2. **ODBC DSN Integration:** Gunakan driver native [sdks/odbc/](../../sdks/odbc/README.md) dan pilih **ODBC** di Power BI Desktop (`Get Data -> Other -> ODBC`).
