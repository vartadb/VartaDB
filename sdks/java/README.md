# VartaDB Java Connector (`sdks/java`)

Zero-dependency Java 17+ connector for the VartaDB `/v1` HTTP JSON API (`java.net.http.HttpClient`, TLS 1.3 first).

## Features

- Zero external JAR dependencies (`pom.xml` compatible, compilable directly with `javac`)
- TLS 1.3 default with HTTPS hostname verification + optional custom CA PEM (`Path caCertPath`)
- VartaQL (`QueryLanguage.VARTAQL`) & SQL (`QueryLanguage.SQL`) with typed parameters
- `AutoCloseable` `VartaTransaction` (automatic rollback on close if uncommitted)
- Multi-database `X-Varta-Database` scoping (`setDatabase`, `listDatabases`, `createDatabase`, `deleteDatabase`)
- Idempotency (`lookupRequestId`), CDC (`cdcSince`), `/v1/capabilities`, `/v1/health`, `/v1/ready`, `/v1/metrics`

## Quick Usage

```java
import io.vartadb.client.*;
import java.nio.file.Path;
import java.time.Duration;
import java.util.Map;

VartaClient client = new VartaClient(
    "https://127.0.0.1:7443",
    Path.of("/path/to/server.crt"),
    Duration.ofSeconds(10)
);
client.login("admin", "password");
Map<String, Object> res = client.query(
    "SELECT _id, name FROM users WHERE age >= $1",
    Map.of("$1", 21),
    QueryLanguage.SQL
);
client.logout();
```

## Compile & Test

```sh
javac -d /tmp/vartadb-java-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  sdks/java/src/test/java/io/vartadb/client/*.java
java -cp /tmp/vartadb-java-test io.vartadb.client.VartaClientTest
```
