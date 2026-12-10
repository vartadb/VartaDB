# VartaDB JDBC Type-4 Driver (`sdks/jdbc`)

Standard `java.sql.Driver` (`jdbc:vartadb://host:port[/database][?params]`) built over `io.vartadb:vartadb-client` (`VartaClient`, TLS 1.3 first).

## Connection URL

```text
jdbc:vartadb://127.0.0.1:7443/my_db?caCert=/path/to/server.crt&language=sql&timeoutMs=15000
```

- Rejects `scheme=http` for non-loopback hosts.
- Supports JDBC positional `?` placeholders (automatically translated outside string literals to `$1, $2, ...` for SQL S1/S2).
- Maps `setAutoCommit(false)` / `commit()` / `rollback()` to MVCC `/v1/transactions` and `setCatalog(...)` to `X-Varta-Database`.

## Quick Usage

```java
Properties props = new Properties();
props.setProperty("user", "admin");
props.setProperty("password", "secret");

try (Connection conn = DriverManager.getConnection(
        "jdbc:vartadb://127.0.0.1:7443/default?caCert=/path/to/server.crt", props);
     PreparedStatement ps = conn.prepareStatement("SELECT _id, name FROM users WHERE age >= ?")) {
    ps.setInt(1, 21);
    try (ResultSet rs = ps.executeQuery()) {
        while (rs.next()) {
            System.out.println(rs.getString("_id") + ": " + rs.getString("name"));
        }
    }
}
```

## Compile & Test

```sh
javac -d /tmp/vartadb-jdbc-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/jdbc/src/main/java/io/vartadb/jdbc/*.java \
  sdks/jdbc/src/test/java/io/vartadb/jdbc/*.java
cp -r sdks/jdbc/src/main/resources/* /tmp/vartadb-jdbc-test/
java -cp /tmp/vartadb-jdbc-test io.vartadb.jdbc.VartaJdbcTest
```
