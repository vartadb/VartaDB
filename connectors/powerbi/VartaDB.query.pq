let
    Source = VartaDB.Contents("https://127.0.0.1:7443", "default"),
    QueryResult = VartaDB.Query("https://127.0.0.1:7443", "SELECT _id, status FROM orders LIMIT 100", "sql", "default")
in
    QueryResult
